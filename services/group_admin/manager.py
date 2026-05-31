"""
群组管理模块：贝叶斯广告拦截（bayes_spam_sniper）+ 封禁/忽略等。

执法与 spam 处置分别见 enforcement.py / spam_handler.py；本文件为编排入口。
"""
import logging
from typing import Dict, List, Optional, Set

import aiosqlite
from aiogram import Bot, types
from aiogram.types import ChatMemberAdministrator, ChatMemberOwner

from services.group_admin.enforcement import EnforcementMixin
from services.group_admin.guest_bot_bindings import GuestBotBindingStore
from services.group_admin.ignore_list import IgnoreListMixin
from services.group_admin.image_checks import ImageChecksMixin
from services.group_admin.repo import DB_FILE
from services.group_admin.spam_handler import SpamHandlerMixin
from services.group_admin.stats import StatsMixin
from services.group_admin.warnings import WarningsMixin

logger = logging.getLogger(__name__)

# 兼容旧 import（关键词模块已停用，仅保留符号）
ALL_BANNED_KEYWORDS: list = []


class GroupAdmin(
    EnforcementMixin,
    WarningsMixin,
    SpamHandlerMixin,
    IgnoreListMixin,
    StatsMixin,
    ImageChecksMixin,
):
    """群组管理类（薄编排层 + mixin 能力）。"""

    def __init__(self):
        self.user_warnings: Dict[int, int] = {}
        self.banned_users: Dict[int, Set[int]] = {}
        self.ignored_users: Dict[int, Set[int]] = {}
        self.guest_bot_bindings = GuestBotBindingStore()
        self.async_init_done = False

    async def init_db(self):
        """初始化数据库"""
        if self.async_init_done:
            return

        DB_FILE.parent.mkdir(parents=True, exist_ok=True)

        async with aiosqlite.connect(DB_FILE) as conn:
            await conn.execute("PRAGMA journal_mode=WAL")
            await conn.execute("PRAGMA synchronous=NORMAL")
            await conn.execute("""
                CREATE TABLE IF NOT EXISTS violations (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    chat_id INTEGER NOT NULL,
                    user_id INTEGER NOT NULL,
                    username TEXT,
                    message_text TEXT,
                    violation_type TEXT,
                    action_taken TEXT,
                    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
                )
            """)
            await conn.execute("""
                CREATE TABLE IF NOT EXISTS banned_users (
                    user_id INTEGER PRIMARY KEY,
                    chat_id INTEGER,
                    reason TEXT,
                    banned_by INTEGER,
                    banned_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                    unbanned_at TIMESTAMP
                )
            """)
            await conn.execute("""
                CREATE TABLE IF NOT EXISTS warnings (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    chat_id INTEGER NOT NULL,
                    user_id INTEGER NOT NULL,
                    warning_count INTEGER DEFAULT 1,
                    last_warning_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
                )
            """)
            await conn.execute("""
                CREATE TABLE IF NOT EXISTS user_image_sends (
                    chat_id INTEGER NOT NULL,
                    user_id INTEGER NOT NULL,
                    first_image_sent_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                    PRIMARY KEY (chat_id, user_id)
                )
            """)
            await conn.execute("""
                CREATE TABLE IF NOT EXISTS chat_banned_keywords (
                    chat_id INTEGER NOT NULL,
                    keyword TEXT NOT NULL,
                    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                    PRIMARY KEY (chat_id, keyword)
                )
            """)
            await conn.execute("""
                CREATE TABLE IF NOT EXISTS ignored_users (
                    chat_id INTEGER NOT NULL,
                    user_id INTEGER NOT NULL,
                    ignored_by INTEGER,
                    ignored_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                    PRIMARY KEY (chat_id, user_id)
                )
            """)
            await self.guest_bot_bindings.ensure_table(conn)
            await conn.commit()

        await self.guest_bot_bindings.load_all()

        async with aiosqlite.connect(DB_FILE) as conn:
            async with conn.execute(
                "SELECT chat_id, user_id FROM banned_users WHERE unbanned_at IS NULL"
            ) as cursor:
                rows = await cursor.fetchall()
                banned: Dict[int, Set[int]] = {}
                for chat_id, user_id in rows:
                    if chat_id is None:
                        continue
                    banned.setdefault(int(chat_id), set()).add(int(user_id))
                self.banned_users = banned

        async with aiosqlite.connect(DB_FILE) as conn:
            async with conn.execute("SELECT chat_id, user_id FROM ignored_users") as cursor:
                rows = await cursor.fetchall()
                ignored_map: Dict[int, Set[int]] = {}
                for chat_id, user_id in rows:
                    ignored_map.setdefault(int(chat_id), set()).add(int(user_id))
                self.ignored_users = ignored_map

        self.async_init_done = True
        logger.info("群组管理数据库初始化完成")

    def is_user_banned_in_chat(self, chat_id: int, user_id: int) -> bool:
        return user_id in self.banned_users.get(chat_id, set())

    async def bind_guest_bot_caller(
        self,
        chat_id: int,
        bot_user_id: int,
        caller_user_id: int,
        caller_username: str = "",
    ) -> None:
        await self.guest_bot_bindings.bind(
            chat_id, bot_user_id, caller_user_id, caller_username
        )

    async def lookup_guest_bot_caller(
        self, chat_id: int, bot_user_id: int
    ) -> Optional[tuple[int, str]]:
        return await self.guest_bot_bindings.lookup(chat_id, bot_user_id)

    async def is_admin(self, bot: Bot, chat_id: int, user_id: int) -> bool:
        """检查用户是否为管理员"""
        try:
            member = await bot.get_chat_member(chat_id, user_id)
            return isinstance(member, (ChatMemberAdministrator, ChatMemberOwner))
        except Exception as e:
            logger.error(f"检查管理员权限失败: {e}")
            return False

    async def is_bot_admin(self, bot: Bot, chat_id: int) -> bool:
        """检查机器人是否为管理员"""
        try:
            bot_member = await bot.get_chat_member(chat_id, bot.id)
            return isinstance(bot_member, (ChatMemberAdministrator, ChatMemberOwner))
        except Exception as e:
            logger.error(f"检查机器人管理员权限失败: {e}")
            return False

    async def check_bayes_spam(
        self,
        chat_id: int,
        text: str,
        *,
        user_display_name: str = "",
    ) -> Optional[float]:
        """贝叶斯判定为广告时返回 spam 概率，否则 None。"""
        from services.group_admin.bayes_spam import get_detector

        result = await get_detector().classify_message(
            text,
            chat_id=chat_id,
            user_display_name=user_display_name,
        )
        if result.is_spam:
            return result.p_spam
        return None

    async def train_bayes_spam(
        self,
        text: str,
        *,
        chat_id: Optional[int],
        user_id: Optional[int] = None,
        training_target: str = "message_content",
    ) -> None:
        from services.group_admin.bayes_spam import get_detector

        await get_detector().train_spam(
            text,
            chat_id=chat_id,
            user_id=user_id,
            training_target=training_target,
        )

    async def train_bayes_ham(
        self,
        text: str,
        *,
        chat_id: Optional[int],
        user_id: Optional[int] = None,
        training_target: str = "message_content",
    ) -> None:
        from services.group_admin.bayes_spam import get_detector

        await get_detector().train_ham(
            text,
            chat_id=chat_id,
            user_id=user_id,
            training_target=training_target,
        )

    async def check_and_handle_message(self, bot: Bot, message: types.Message) -> bool:
        """仅贝叶斯广告识别（含 BSS 汉字空格规则），自动删消息。"""
        from config.performance import MODERATE_OTHER_BOT_MESSAGES
        from utils.moderation_actor import (
            log_message_sender_context,
            log_moderation_actor_resolution,
            message_sent_by_other_bot,
            resolve_moderation_actor,
        )

        if message.chat.type not in ["group", "supergroup", "channel"]:
            return False

        message_text = (message.text or message.caption or "").strip()
        if not message_text:
            return False
        if message_text.startswith("/"):
            return False

        actor = await resolve_moderation_actor(message, self)
        if message_sent_by_other_bot(message) or getattr(
            message, "guest_bot_caller_user", None
        ):
            log_message_sender_context(message, tag="check_and_handle")
            log_moderation_actor_resolution(message, actor, tag="check_and_handle")
        if message_sent_by_other_bot(message) and actor is None:
            if not MODERATE_OTHER_BOT_MESSAGES:
                return False
            try:
                me = await bot.get_me()
                if message.from_user and message.from_user.id == me.id:
                    return False
            except Exception:
                pass

        display = actor.display_name if actor else ""
        if not display and message.from_user:
            display = " ".join(
                filter(
                    None,
                    [
                        message.from_user.first_name,
                        message.from_user.last_name,
                        message.from_user.username,
                    ],
                )
            )
        p_spam = await self.check_bayes_spam(
            message.chat.id, message_text, user_display_name=display
        )
        if p_spam is not None:
            logger.info(
                "bayes spam chat_id=%s p=%.4f text=%r",
                message.chat.id,
                p_spam,
                message_text[:120],
            )
            await self.handle_bayes_spam(bot, message, p_spam=p_spam)
            return True

        return False

    async def describe_banned_member(
        self, bot: Bot, chat_id: int, user_id: int
    ) -> dict:
        """封禁列表展示用：区分真人/机器人及访客绑定关系。"""
        is_bot = False
        display_name = str(user_id)
        try:
            member = await bot.get_chat_member(chat_id, user_id)
            u = member.user
            is_bot = bool(u.is_bot)
            display_name = u.username or u.first_name or str(user_id)
        except Exception:
            pass

        bound_caller_id: Optional[int] = None
        bound_caller_name = ""
        if is_bot:
            hit = await self.lookup_guest_bot_caller(chat_id, user_id)
            if hit:
                bound_caller_id, bound_caller_name = hit[0], hit[1]

        linked_bot_ids: List[int] = []
        if not is_bot:
            linked_bot_ids = await self.guest_bot_bindings.list_bots_for_caller_async(
                chat_id, user_id
            )

        return {
            "user_id": user_id,
            "display_name": display_name,
            "is_bot": is_bot,
            "bound_caller_id": bound_caller_id,
            "bound_caller_name": bound_caller_name,
            "linked_bot_ids": linked_bot_ids,
        }

    async def list_banned_users(self, chat_id: int) -> List[dict]:
        """本群封禁列表（供 /listbanuser）。"""
        if not self.async_init_done:
            await self.init_db()
        out: List[dict] = []
        async with aiosqlite.connect(DB_FILE) as conn:
            async with conn.execute(
                """
                SELECT user_id, reason, banned_at, banned_by
                FROM banned_users
                WHERE chat_id = ? AND unbanned_at IS NULL
                ORDER BY banned_at DESC
                """,
                (chat_id,),
            ) as cur:
                rows = await cur.fetchall()
        for uid, reason, banned_at, banned_by in rows:
            out.append(
                {
                    "user_id": uid,
                    "reason": reason or "",
                    "banned_at": banned_at,
                    "banned_by": banned_by,
                }
            )
        return out

    def format_ban_list_line(self, row: dict, desc: dict) -> str:
        """生成单条封禁记录的 HTML 行。"""
        uid = row["user_id"]
        reason = row["reason"] or "—"
        name = desc["display_name"]
        label = f"@{name}" if name and not str(name).isdigit() else name

        if desc["is_bot"]:
            if desc["bound_caller_id"]:
                caller = desc["bound_caller_name"] or str(desc["bound_caller_id"])
                caller_label = (
                    f"@{caller}"
                    if caller and not str(caller).isdigit()
                    else str(desc["bound_caller_id"])
                )
                kind = (
                    f"🤖 机器人 {label} · <code>{uid}</code>\n"
                    f"  └ 绑定真人 {caller_label} · <code>{desc['bound_caller_id']}</code>"
                )
            else:
                kind = (
                    f"🤖 机器人 {label} · <code>{uid}</code>\n"
                    f"  └ <i>未绑定真人</i>（/markspam 时未记录 guest_bot_caller）"
                )
        else:
            kind = f"👤 真人 {label} · <code>{uid}</code>"
            bots = desc.get("linked_bot_ids") or []
            if bots:
                bot_ids = ", ".join(f"<code>{b}</code>" for b in bots)
                kind += f"\n  └ 关联机器人: {bot_ids}"

        return f"\n• {kind}\n  原因: {reason}"


group_admin = GroupAdmin()
