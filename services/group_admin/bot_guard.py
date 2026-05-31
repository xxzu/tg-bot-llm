"""群内机器人管控（anti-ad-bot）。

策略：Telegram 广告多由「进群→刷广告→退群」的机器人发出，而正规工具机器人
几乎都会被立刻设为群管理员。因此：当**新机器人**入群时启动一个宽限计时器
（默认 5 分钟），到期仍未被设为群管理员，则**永久禁言**（移除发言权限）并在群内
@提示管理员（管理员可 /unmute 手动解除）。

约定：
- handler 极薄，全部逻辑在本服务（services/group_admin）。
- 计时器使用 asyncio.Task（进程内）；同时把待检查项持久化到 group_admin.db，
  以便机器人重启后重新装载并重新计时 / 对已过期项立即评估。
- 白名单机器人永不自动禁言；我们自己的机器人、已是群管理员的机器人也永不禁言。
"""
from __future__ import annotations

import asyncio
import logging
import time
from datetime import datetime
from typing import Dict, List, Optional, Tuple

import aiosqlite
from aiogram import Bot
from aiogram.exceptions import TelegramBadRequest
from aiogram.types import (
    ChatMemberAdministrator,
    ChatMemberOwner,
    ChatMemberRestricted,
    ChatPermissions,
)

from services.group_admin.repo import DB_FILE

logger = logging.getLogger(__name__)

# pending.status 取值
STATUS_PENDING = "pending"      # 计时中 / 待评估
STATUS_MUTED = "muted"          # 已自动禁言
STATUS_PROMOTED = "promoted"    # 已被设为管理员，放行
STATUS_LEFT = "left"            # 机器人已退群 / 被移出
STATUS_CLEARED = "cleared"      # 因功能关闭 / 白名单等放行
STATUS_FAILED = "failed"        # 尝试禁言失败（权限不足等）

_MUTE_PERMS = ChatPermissions(
    can_send_messages=False,
    can_send_audios=False,
    can_send_documents=False,
    can_send_photos=False,
    can_send_videos=False,
    can_send_video_notes=False,
    can_send_voice_notes=False,
    can_send_polls=False,
    can_send_other_messages=False,
    can_add_web_page_previews=False,
)


class BotGuardService:
    """新机器人入群管控：计时 + 持久化 + 自动禁言。"""

    def __init__(self) -> None:
        # (chat_id, bot_id) -> asyncio.Task
        self._tasks: Dict[Tuple[int, int], asyncio.Task] = {}
        # chat_id -> {bot_id: username}
        self._whitelist: Dict[int, Dict[int, str]] = {}
        self._initialized = False

    # ---------------------------------------------------------------- tables
    async def ensure_tables(self, conn: aiosqlite.Connection) -> None:
        await conn.execute(
            """
            CREATE TABLE IF NOT EXISTS bot_guard_pending (
                chat_id INTEGER NOT NULL,
                bot_id INTEGER NOT NULL,
                username TEXT,
                join_time TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                due_time REAL NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                PRIMARY KEY (chat_id, bot_id)
            )
            """
        )
        await conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_bot_guard_pending_status "
            "ON bot_guard_pending(status)"
        )
        await conn.execute(
            """
            CREATE TABLE IF NOT EXISTS bot_guard_whitelist (
                chat_id INTEGER NOT NULL,
                bot_id INTEGER NOT NULL,
                username TEXT,
                added_by INTEGER,
                added_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                PRIMARY KEY (chat_id, bot_id)
            )
            """
        )

    async def init(self) -> None:
        """创建表并把白名单加载进内存缓存。"""
        if self._initialized:
            return
        DB_FILE.parent.mkdir(parents=True, exist_ok=True)
        async with aiosqlite.connect(DB_FILE) as conn:
            await conn.execute("PRAGMA journal_mode=WAL")
            await self.ensure_tables(conn)
            await conn.commit()
            async with conn.execute(
                "SELECT chat_id, bot_id, username FROM bot_guard_whitelist"
            ) as cur:
                rows = await cur.fetchall()
        self._whitelist.clear()
        for chat_id, bot_id, username in rows:
            self._whitelist.setdefault(int(chat_id), {})[int(bot_id)] = (
                username or str(bot_id)
            )
        self._initialized = True
        logger.info(
            "机器人管控初始化完成：白名单 %s 条",
            sum(len(v) for v in self._whitelist.values()),
        )

    # ----------------------------------------------------------- whitelist
    def is_whitelisted(self, chat_id: int, bot_id: int) -> bool:
        return int(bot_id) in self._whitelist.get(int(chat_id), {})

    def list_whitelist(self, chat_id: int) -> Dict[int, str]:
        return dict(self._whitelist.get(int(chat_id), {}))

    async def add_whitelist(
        self, chat_id: int, bot_id: int, username: str = "", added_by: int = 0
    ) -> None:
        name = username or str(bot_id)
        self._whitelist.setdefault(int(chat_id), {})[int(bot_id)] = name
        async with aiosqlite.connect(DB_FILE) as conn:
            await conn.execute("PRAGMA journal_mode=WAL")
            await self.ensure_tables(conn)
            await conn.execute(
                """
                INSERT INTO bot_guard_whitelist (chat_id, bot_id, username, added_by, added_at)
                VALUES (?, ?, ?, ?, ?)
                ON CONFLICT(chat_id, bot_id) DO UPDATE SET
                    username = excluded.username,
                    added_by = excluded.added_by
                """,
                (int(chat_id), int(bot_id), name, int(added_by), datetime.now()),
            )
            await conn.commit()
        logger.info("机器人加入白名单 chat_id=%s bot_id=%s name=%s", chat_id, bot_id, name)

    async def remove_whitelist(self, chat_id: int, bot_id: int) -> bool:
        existed = int(bot_id) in self._whitelist.get(int(chat_id), {})
        self._whitelist.get(int(chat_id), {}).pop(int(bot_id), None)
        async with aiosqlite.connect(DB_FILE) as conn:
            await conn.execute("PRAGMA journal_mode=WAL")
            await self.ensure_tables(conn)
            await conn.execute(
                "DELETE FROM bot_guard_whitelist WHERE chat_id = ? AND bot_id = ?",
                (int(chat_id), int(bot_id)),
            )
            await conn.commit()
        return existed

    # ------------------------------------------------------------- pending
    async def _set_status(self, chat_id: int, bot_id: int, status: str) -> None:
        async with aiosqlite.connect(DB_FILE) as conn:
            await conn.execute("PRAGMA journal_mode=WAL")
            await self.ensure_tables(conn)
            await conn.execute(
                "UPDATE bot_guard_pending SET status = ?, updated_at = ? "
                "WHERE chat_id = ? AND bot_id = ?",
                (status, datetime.now(), int(chat_id), int(bot_id)),
            )
            await conn.commit()

    async def _upsert_pending(
        self, chat_id: int, bot_id: int, username: str, due_time: float
    ) -> None:
        async with aiosqlite.connect(DB_FILE) as conn:
            await conn.execute("PRAGMA journal_mode=WAL")
            await self.ensure_tables(conn)
            await conn.execute(
                """
                INSERT INTO bot_guard_pending
                    (chat_id, bot_id, username, join_time, due_time, status, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(chat_id, bot_id) DO UPDATE SET
                    username = excluded.username,
                    join_time = excluded.join_time,
                    due_time = excluded.due_time,
                    status = excluded.status,
                    updated_at = excluded.updated_at
                """,
                (
                    int(chat_id),
                    int(bot_id),
                    username or str(bot_id),
                    datetime.now(),
                    float(due_time),
                    STATUS_PENDING,
                    datetime.now(),
                ),
            )
            await conn.commit()

    async def _get_status(self, chat_id: int, bot_id: int) -> Optional[str]:
        async with aiosqlite.connect(DB_FILE) as conn:
            async with conn.execute(
                "SELECT status FROM bot_guard_pending WHERE chat_id = ? AND bot_id = ?",
                (int(chat_id), int(bot_id)),
            ) as cur:
                row = await cur.fetchone()
        return row[0] if row else None

    async def list_pending_rows(self, chat_id: int) -> List[dict]:
        """本群所有被追踪过的机器人记录（含历史状态），供 /listbots 使用。"""
        async with aiosqlite.connect(DB_FILE) as conn:
            await self.ensure_tables(conn)
            async with conn.execute(
                "SELECT bot_id, username, join_time, status FROM bot_guard_pending "
                "WHERE chat_id = ? ORDER BY join_time DESC",
                (int(chat_id),),
            ) as cur:
                rows = await cur.fetchall()
        return [
            {
                "bot_id": int(r[0]),
                "username": r[1] or str(r[0]),
                "join_time": r[2],
                "status": r[3],
            }
            for r in rows
        ]

    # --------------------------------------------------------- join + timer
    async def record_join(
        self, bot: Bot, chat_id: int, bot_id: int, username: str = ""
    ) -> None:
        """记录一个新机器人入群并安排到期检查。

        门控（功能开关/白名单/是否已是管理员）统一在到期评估时再判定，
        以便入群后再开启功能或加白名单也能生效。
        """
        from config.performance import BOT_GUARD_GRACE_SEC

        grace = max(5, int(BOT_GUARD_GRACE_SEC))
        due = time.time() + grace
        await self._upsert_pending(chat_id, bot_id, username, due)
        logger.info(
            "机器人入群追踪 chat_id=%s bot_id=%s name=%s 宽限=%ss",
            chat_id,
            bot_id,
            username or bot_id,
            grace,
        )
        self._schedule(bot, chat_id, bot_id, grace)

    def _schedule(self, bot: Bot, chat_id: int, bot_id: int, delay: float) -> None:
        key = (int(chat_id), int(bot_id))
        old = self._tasks.get(key)
        if old and not old.done():
            old.cancel()
        self._tasks[key] = asyncio.create_task(
            self._delayed_check(bot, chat_id, bot_id, delay)
        )

    async def _delayed_check(
        self, bot: Bot, chat_id: int, bot_id: int, delay: float
    ) -> None:
        try:
            if delay > 0:
                await asyncio.sleep(delay)
            await self._evaluate(bot, chat_id, bot_id)
        except asyncio.CancelledError:
            raise
        except Exception:
            logger.exception(
                "机器人管控到期检查异常 chat_id=%s bot_id=%s", chat_id, bot_id
            )
        finally:
            self._tasks.pop((int(chat_id), int(bot_id)), None)

    async def cancel_pending(
        self, chat_id: int, bot_id: int, status: str
    ) -> None:
        """提前结束某机器人的待检查（被设为管理员 / 退群等）。"""
        key = (int(chat_id), int(bot_id))
        task = self._tasks.pop(key, None)
        if task and not task.done():
            task.cancel()
        cur = await self._get_status(chat_id, bot_id)
        if cur == STATUS_PENDING:
            await self._set_status(chat_id, bot_id, status)
            logger.info(
                "机器人管控提前结束 chat_id=%s bot_id=%s -> %s",
                chat_id,
                bot_id,
                status,
            )

    async def rearm_pending(self, bot: Bot) -> None:
        """启动时重新装载未决检查：未到期的重新计时，已过期的立即评估。"""
        async with aiosqlite.connect(DB_FILE) as conn:
            await self.ensure_tables(conn)
            async with conn.execute(
                "SELECT chat_id, bot_id, due_time FROM bot_guard_pending WHERE status = ?",
                (STATUS_PENDING,),
            ) as cur:
                rows = await cur.fetchall()
        now = time.time()
        armed = 0
        for chat_id, bot_id, due_time in rows:
            delay = max(0.0, float(due_time) - now)
            self._schedule(bot, int(chat_id), int(bot_id), delay)
            armed += 1
        if armed:
            logger.info("机器人管控：已重新装载 %s 个待检查计时器", armed)

    # ---------------------------------------------------------- evaluation
    async def _evaluate(self, bot: Bot, chat_id: int, bot_id: int) -> None:
        from models.group_config import is_bot_guard_enabled

        status = await self._get_status(chat_id, bot_id)
        if status != STATUS_PENDING:
            return  # 已被其它路径处理

        # 我们自己的机器人永不处置
        try:
            me = await bot.get_me()
            if int(bot_id) == me.id:
                await self._set_status(chat_id, bot_id, STATUS_CLEARED)
                return
        except Exception:
            pass

        # 功能关闭（全局或本群）→ 放行
        if not await is_bot_guard_enabled(chat_id):
            await self._set_status(chat_id, bot_id, STATUS_CLEARED)
            return

        # 白名单 → 放行
        if self.is_whitelisted(chat_id, bot_id):
            await self._set_status(chat_id, bot_id, STATUS_CLEARED)
            return

        # 查询当前成员状态
        try:
            member = await bot.get_chat_member(chat_id, bot_id)
        except TelegramBadRequest:
            await self._set_status(chat_id, bot_id, STATUS_LEFT)
            return
        except Exception as e:
            logger.warning(
                "机器人管控查询成员失败 chat_id=%s bot_id=%s: %s", chat_id, bot_id, e
            )
            await self._set_status(chat_id, bot_id, STATUS_FAILED)
            return

        if isinstance(member, (ChatMemberAdministrator, ChatMemberOwner)):
            await self._set_status(chat_id, bot_id, STATUS_PROMOTED)
            logger.info("机器人 %s 已是群管理员，放行", bot_id)
            return

        member_status = getattr(member, "status", "")
        if member_status in ("left", "kicked"):
            await self._set_status(chat_id, bot_id, STATUS_LEFT)
            return

        # 已经被禁言（restricted 且不能发言）→ 视为已处置
        if isinstance(member, ChatMemberRestricted) and not member.can_send_messages:
            await self._set_status(chat_id, bot_id, STATUS_MUTED)
            return

        username = getattr(getattr(member, "user", None), "username", None)
        await self._mute_and_notify(bot, chat_id, bot_id, username)

    async def _mute_and_notify(
        self, bot: Bot, chat_id: int, bot_id: int, username: Optional[str]
    ) -> None:
        mention = f"@{username}" if username else f"<code>{bot_id}</code>"
        try:
            await bot.restrict_chat_member(
                chat_id,
                bot_id,
                permissions=_MUTE_PERMS,
            )
        except TelegramBadRequest as e:
            err = (e.message or str(e)).lower()
            await self._set_status(chat_id, bot_id, STATUS_FAILED)
            logger.warning(
                "机器人管控禁言失败 chat_id=%s bot_id=%s: %s", chat_id, bot_id, e
            )
            if "not enough rights" in err or "can_restrict" in err or "rights" in err:
                await self._safe_send(
                    bot,
                    chat_id,
                    f"⚠️ 检测到疑似广告机器人 {mention} 进群 5 分钟内未被设为管理员，"
                    "但我<b>无法自动禁言</b>：请给我『封禁用户』权限（can_restrict_members）。",
                )
            else:
                await self._safe_send(
                    bot,
                    chat_id,
                    f"⚠️ 尝试自动禁言机器人 {mention} 失败：{e}",
                )
            return
        except Exception as e:
            await self._set_status(chat_id, bot_id, STATUS_FAILED)
            logger.warning(
                "机器人管控禁言异常 chat_id=%s bot_id=%s: %s", chat_id, bot_id, e
            )
            return

        await self._set_status(chat_id, bot_id, STATUS_MUTED)
        logger.info("已自动禁言机器人 chat_id=%s bot_id=%s", chat_id, bot_id)
        await self._safe_send(
            bot,
            chat_id,
            f"🤖 检测到机器人 {mention} 进群 5 分钟内未被设为管理员，已自动禁言。"
            "管理员可 <code>/unmute</code> 或在群设置中解除。",
        )

    @staticmethod
    async def _safe_send(bot: Bot, chat_id: int, text: str) -> None:
        try:
            await bot.send_message(chat_id, text, parse_mode="HTML")
        except Exception as e:
            logger.debug("机器人管控提示发送失败: %s", e)


# 对外单例
bot_guard = BotGuardService()
