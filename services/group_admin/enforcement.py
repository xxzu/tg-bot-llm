"""群管执法：Telegram API 封禁/禁言/踢出/删消息。"""
from __future__ import annotations

import asyncio
import logging
from datetime import datetime, timedelta
from typing import TYPE_CHECKING, Optional

from aiogram import Bot
from aiogram.exceptions import TelegramBadRequest
from aiogram.types import ChatMemberRestricted, ChatPermissions

from services.group_admin.repo import DB_FILE

if TYPE_CHECKING:
    pass

import aiosqlite

logger = logging.getLogger(__name__)


class EnforcementMixin:
    """GroupAdmin 执法能力 mixin（依赖 is_admin / is_bot_admin / banned_users）。"""

    banned_users: dict

    async def is_admin(self, bot: Bot, chat_id: int, user_id: int) -> bool:
        raise NotImplementedError

    async def is_bot_admin(self, bot: Bot, chat_id: int) -> bool:
        raise NotImplementedError

    async def delete_message(self, bot: Bot, chat_id: int, message_id: int) -> bool:
        """删除消息"""
        try:
            await bot.delete_message(chat_id, message_id)
            return True
        except TelegramBadRequest as e:
            logger.warning(f"删除消息失败: {e}")
            return False
        except Exception as e:
            logger.error(f"删除消息异常: {e}")
            return False

    async def ban_user(
        self,
        bot: Bot,
        chat_id: int,
        user_id: int,
        reason: str = "",
        banned_by: int = 0,
    ) -> bool:
        """封禁用户"""
        try:
            if not await self.is_bot_admin(bot, chat_id):
                logger.warning(f"机器人不是管理员，无法封禁用户 {user_id}")
                return False

            await bot.ban_chat_member(chat_id, user_id)

            async with aiosqlite.connect(DB_FILE) as conn:
                await conn.execute("PRAGMA journal_mode=WAL")
                await conn.execute("PRAGMA synchronous=NORMAL")
                await conn.execute(
                    """
                    INSERT OR REPLACE INTO banned_users (user_id, chat_id, reason, banned_by, banned_at)
                    VALUES (?, ?, ?, ?, ?)
                    """,
                    (user_id, chat_id, reason, banned_by, datetime.now()),
                )
                await conn.commit()

            self.banned_users.setdefault(chat_id, set()).add(user_id)
            logger.info(f"用户 {user_id} 已被封禁，原因: {reason}")
            return True
        except Exception as e:
            logger.error(f"封禁用户失败: {e}")
            return False

    async def unban_user(self, bot: Bot, chat_id: int, user_id: int) -> bool:
        """解封用户"""
        try:
            if not await self.is_bot_admin(bot, chat_id):
                return False

            await bot.unban_chat_member(chat_id, user_id)

            async with aiosqlite.connect(DB_FILE) as conn:
                await conn.execute("PRAGMA journal_mode=WAL")
                await conn.execute("PRAGMA synchronous=NORMAL")
                await conn.execute(
                    """
                    UPDATE banned_users
                    SET unbanned_at = ?
                    WHERE user_id = ? AND chat_id = ?
                    """,
                    (datetime.now(), user_id, chat_id),
                )
                await conn.commit()

            self.banned_users.get(chat_id, set()).discard(user_id)
            logger.info(f"用户 {user_id} 已被解封")
            return True
        except Exception as e:
            logger.error(f"解封用户失败: {e}")
            return False

    async def kick_user(
        self, bot: Bot, chat_id: int, user_id: int, reason: str = ""
    ) -> bool:
        """踢出用户（可以重新加入）"""
        try:
            if not await self.is_bot_admin(bot, chat_id):
                return False

            await bot.ban_chat_member(chat_id, user_id)
            await asyncio.sleep(1)
            await bot.unban_chat_member(chat_id, user_id)

            logger.info(f"用户 {user_id} 已被踢出，原因: {reason}")
            return True
        except Exception as e:
            logger.error(f"踢出用户失败: {e}")
            return False

    async def _get_member_participation(
        self, bot: Bot, chat_id: int, user_id: int
    ) -> tuple[str, bool]:
        """
        查询成员在群内的状态。
        返回 (status 字符串, 是否仍在群内可发言)。
        """
        try:
            member = await bot.get_chat_member(chat_id, user_id)
            status = getattr(member, "status", None) or "unknown"
            in_chat = status in ("creator", "administrator", "member") or isinstance(
                member, ChatMemberRestricted
            )
            return status, in_chat
        except TelegramBadRequest as e:
            err = (e.message or str(e)).lower()
            if "user not found" in err or "participant" in err or "not found" in err:
                return "not_in_chat", False
            logger.warning(
                "查询成员状态失败 chat_id=%s user_id=%s: %s", chat_id, user_id, e
            )
            return "unknown", False
        except Exception as e:
            logger.warning(
                "查询成员状态失败 chat_id=%s user_id=%s: %s", chat_id, user_id, e
            )
            return "unknown", False

    async def _remove_associated_spam_bot(
        self,
        bot: Bot,
        chat_id: int,
        bot_user_id: Optional[int],
        reason: str,
        *,
        use_ban: bool,
    ) -> str:
        """处置发送广告的机器人（一律封禁）。"""
        if not bot_user_id:
            return ""
        try:
            me = await bot.get_me()
            if bot_user_id == me.id:
                return ""
        except Exception:
            pass

        member_status, in_chat = await self._get_member_participation(
            bot, chat_id, bot_user_id
        )
        if await self.is_admin(bot, chat_id, bot_user_id):
            logger.warning(
                "广告机器人 %s 为群管理员(status=%s in_chat=%s)，无法移出",
                bot_user_id,
                member_status,
                in_chat,
            )
            return "对应机器人为群管理员，无法移出（请人工取消其管理员）"

        bot_reason = f"{reason}（广告机器人）"
        ok = await self.ban_user(
            bot, chat_id, bot_user_id, bot_reason, banned_by=bot.id
        )
        if ok:
            if in_chat:
                text = "已封禁对应机器人"
            else:
                text = "已封禁对应机器人（其已不在群内，禁止再次加入）"
        else:
            text = "封禁对应机器人失败"
        logger.info(
            "广告机器人处置 chat_id=%s bot_id=%s member_status=%s in_chat=%s "
            "use_ban_cfg=%s forced_ban=True ok=%s",
            chat_id,
            bot_user_id,
            member_status,
            in_chat,
            use_ban,
            ok,
        )
        return text

    async def mute_user(
        self, bot: Bot, chat_id: int, user_id: int, until_date: datetime = None
    ) -> bool:
        """禁言用户"""
        try:
            if not await self.is_bot_admin(bot, chat_id):
                return False

            if await self.is_admin(bot, chat_id, user_id):
                logger.warning(f"不能禁言管理员 {user_id}")
                return False

            if until_date is None:
                until_date = datetime.now() + timedelta(hours=1)

            permissions = ChatPermissions(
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
            await bot.restrict_chat_member(
                chat_id,
                user_id,
                permissions=permissions,
                until_date=until_date,
            )
            logger.info(f"用户 {user_id} 已被禁言至 {until_date}")
            return True
        except Exception as e:
            logger.error(f"禁言用户失败: {e}")
            return False

    async def unmute_user(self, bot: Bot, chat_id: int, user_id: int) -> bool:
        """解除禁言：恢复成员的发言权限。"""
        try:
            if not await self.is_bot_admin(bot, chat_id):
                return False

            permissions = ChatPermissions(
                can_send_messages=True,
                can_send_audios=True,
                can_send_documents=True,
                can_send_photos=True,
                can_send_videos=True,
                can_send_video_notes=True,
                can_send_voice_notes=True,
                can_send_polls=True,
                can_send_other_messages=True,
                can_add_web_page_previews=True,
            )
            await bot.restrict_chat_member(
                chat_id,
                user_id,
                permissions=permissions,
            )
            logger.info(f"用户 {user_id} 已被解除禁言")
            return True
        except Exception as e:
            logger.error(f"解除禁言失败: {e}")
            return False
