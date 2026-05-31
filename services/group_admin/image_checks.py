"""群管图像审核：发图检测条件与视觉违规处置。"""
from __future__ import annotations

import logging
from datetime import datetime
from typing import TYPE_CHECKING

import aiosqlite
from aiogram import Bot, types

from services.group_admin.repo import DB_FILE

if TYPE_CHECKING:
    pass

logger = logging.getLogger(__name__)


class ImageChecksMixin:
    """GroupAdmin 图像检测与视觉审核 mixin。"""

    async_init_done: bool

    async def init_db(self):
        raise NotImplementedError

    async def delete_message(self, bot: Bot, chat_id: int, message_id: int) -> bool:
        raise NotImplementedError

    async def record_violation(
        self,
        chat_id: int,
        user_id: int,
        username: str,
        message_text: str,
        violation_type: str,
        action_taken: str,
    ):
        raise NotImplementedError

    async def ban_user(
        self, bot: Bot, chat_id: int, user_id: int, reason: str = "", banned_by: int = 0
    ) -> bool:
        raise NotImplementedError

    async def warn_user(
        self, bot: Bot, chat_id: int, user_id: int, reason: str = ""
    ) -> int:
        raise NotImplementedError

    async def handle_bayes_spam(
        self,
        bot: Bot,
        message: types.Message,
        *,
        p_spam: float,
        source: str = "auto",
    ) -> bool:
        raise NotImplementedError

    async def _send_group_notice(self, bot: Bot, chat_id: int, text: str) -> bool:
        raise NotImplementedError

    async def should_check_image(self, bot: Bot, chat_id: int, user_id: int) -> bool:
        """检查是否需要检测图像（首次发图或入群不足一周）。"""
        try:
            if not self.async_init_done:
                await self.init_db()

            async with aiosqlite.connect(DB_FILE) as conn:
                await conn.execute("PRAGMA journal_mode=WAL")
                await conn.execute("PRAGMA synchronous=NORMAL")
                async with conn.execute(
                    """
                    SELECT first_image_sent_at FROM user_image_sends
                    WHERE chat_id = ? AND user_id = ?
                    """,
                    (chat_id, user_id),
                ) as cursor:
                    row = await cursor.fetchone()
                    if row is None:
                        return True

            try:
                member = await bot.get_chat_member(chat_id, user_id)
                if hasattr(member, "joined_date") and member.joined_date:
                    join_date = datetime.fromtimestamp(member.joined_date)
                    days_since_join = (datetime.now() - join_date).days
                    if days_since_join < 7:
                        return True
                return False
            except Exception as e:
                logger.error(f"获取用户加入时间失败: {e}")
                return False

        except Exception as e:
            logger.error(f"检查图像检测条件失败: {e}")
            return False

    async def record_image_sent(self, chat_id: int, user_id: int):
        """记录用户发送图像的时间（如果是第一次）"""
        try:
            if not self.async_init_done:
                await self.init_db()

            async with aiosqlite.connect(DB_FILE) as conn:
                await conn.execute("PRAGMA journal_mode=WAL")
                await conn.execute("PRAGMA synchronous=NORMAL")
                await conn.execute(
                    """
                    INSERT OR IGNORE INTO user_image_sends (chat_id, user_id, first_image_sent_at)
                    VALUES (?, ?, ?)
                    """,
                    (chat_id, user_id, datetime.now()),
                )
                await conn.commit()
        except Exception as e:
            logger.error(f"记录图像发送时间失败: {e}")

    async def handle_vision_image_violation(
        self,
        bot: Bot,
        message: types.Message,
        *,
        violation_type: str,
        reason: str,
        confidence: float,
    ) -> tuple[bool, str]:
        """视觉审核判定违规后的处置。返回 (是否已处置, 群内简短说明)。"""
        user = message.from_user
        if not user:
            return False, ""
        chat_id = message.chat.id
        user_id = user.id
        username = user.username or user.first_name or str(user_id)

        caption = (message.caption or "").strip()
        log_text = caption or f"[图片审核 confidence={confidence:.2f}]"

        vtype = (violation_type or "other").lower()
        brief = ""

        if vtype == "porno":
            deleted = await self.delete_message(bot, chat_id, message.message_id)
            if not deleted:
                return False, ""
            await self.record_violation(
                chat_id, user_id, username, log_text, "porno", "视觉审核删除"
            )
            banned = await self.ban_user(
                bot, chat_id, user_id, reason or "色情图片", banned_by=bot.id
            )
            if banned:
                brief = (
                    f"🚫 已删除疑似色情图片，并封禁 @{username}。"
                    f"{('原因：' + reason) if reason else ''}"
                )
            else:
                brief = f"🚫 已删除疑似色情图片。{('原因：' + reason) if reason else ''}"
            await self._send_group_notice(bot, chat_id, brief.strip())
            return True, ""

        if vtype in ("spam", "gambling", "other"):
            await self.handle_bayes_spam(
                bot,
                message,
                p_spam=float(confidence),
                source="vision_image",
            )
            return True, ""

        if vtype == "scam":
            deleted = await self.delete_message(bot, chat_id, message.message_id)
            if not deleted:
                return False, ""
            await self.record_violation(
                chat_id, user_id, username, log_text, "scam", "视觉审核删除"
            )
            warn_n = await self.warn_user(
                bot, chat_id, user_id, reason or "疑似诈骗图片"
            )
            brief = (
                f"⚠️ 已删除疑似诈骗图片，@{username} 累计警告 {warn_n} 次。"
                f"{('原因：' + reason) if reason else ''}"
            )
            from config.group_image_moderation import GROUP_IMAGE_SCAM_WARN_BAN

            if warn_n >= GROUP_IMAGE_SCAM_WARN_BAN:
                if await self.ban_user(
                    bot, chat_id, user_id, "诈骗图片警告达上限", banned_by=bot.id
                ):
                    brief += f"\n🚫 已达 {GROUP_IMAGE_SCAM_WARN_BAN} 次警告，已封禁。"
            await self._send_group_notice(bot, chat_id, brief.strip())
            return True, ""

        return False, ""
