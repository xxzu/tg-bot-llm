"""群管垃圾信息：警告计数、spam 升级、违规记录。"""
from __future__ import annotations

import asyncio
import logging
from datetime import datetime
from typing import TYPE_CHECKING, Dict

import aiosqlite
from aiogram import Bot, types
from aiogram.exceptions import TelegramRetryAfter

from services.group_admin.repo import DB_FILE

if TYPE_CHECKING:
    pass

logger = logging.getLogger(__name__)


class SpamHandlerMixin:
    """GroupAdmin spam 处置 mixin（依赖 EnforcementMixin 方法）。"""

    user_warnings: Dict[int, int]

    async def is_admin(self, bot: Bot, chat_id: int, user_id: int) -> bool:
        raise NotImplementedError

    def is_user_banned_in_chat(self, chat_id: int, user_id: int) -> bool:
        raise NotImplementedError

    async def delete_message(self, bot: Bot, chat_id: int, message_id: int) -> bool:
        raise NotImplementedError

    async def ban_user(
        self, bot: Bot, chat_id: int, user_id: int, reason: str = "", banned_by: int = 0
    ) -> bool:
        raise NotImplementedError

    async def kick_user(
        self, bot: Bot, chat_id: int, user_id: int, reason: str = ""
    ) -> bool:
        raise NotImplementedError

    async def _remove_associated_spam_bot(
        self,
        bot: Bot,
        chat_id: int,
        bot_user_id: int | None,
        reason: str,
        *,
        use_ban: bool,
    ) -> str:
        raise NotImplementedError

    async def _send_group_notice(self, bot: Bot, chat_id: int, text: str) -> bool:
        """发送群管提示，遇 Flood 时等待后重试一次。"""
        for attempt in range(2):
            try:
                await bot.send_message(chat_id, text)
                return True
            except TelegramRetryAfter as e:
                if attempt == 0:
                    logger.warning(
                        "群管提示触发 Flood，%ss 后重试 chat_id=%s",
                        e.retry_after,
                        chat_id,
                    )
                    await asyncio.sleep(float(e.retry_after) + 0.5)
                    continue
                logger.error("群管提示 Flood 重试仍失败: %s", e)
                return False
            except Exception as e:
                logger.error(
                    "发送群管提示失败 chat_id=%s: %s: %s",
                    chat_id,
                    type(e).__name__,
                    e,
                )
                return False
        return False

    async def _notify_spam_warning(
        self,
        bot: Bot,
        message: types.Message,
        chat_id: int,
        notice: str,
    ) -> bool:
        """优先发群公告（不依赖原消息），失败再尝试 reply。"""
        if await self._send_group_notice(bot, chat_id, notice):
            return True
        for attempt in range(2):
            try:
                await message.reply(notice, allow_sending_without_reply=True)
                return True
            except TelegramRetryAfter as e:
                if attempt == 0:
                    await asyncio.sleep(float(e.retry_after) + 0.5)
                    continue
                logger.warning("回复警告 Flood 失败: %s", e)
            except Exception as e:
                logger.warning("回复警告失败: %s", e)
                break
        return False

    async def warn_user(
        self, bot: Bot, chat_id: int, user_id: int, reason: str = ""
    ) -> int:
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
        """记录违规行为"""
        try:
            async with aiosqlite.connect(DB_FILE) as conn:
                await conn.execute("PRAGMA journal_mode=WAL")
                await conn.execute("PRAGMA synchronous=NORMAL")
                await conn.execute(
                    """
                    INSERT INTO violations (chat_id, user_id, username, message_text, violation_type, action_taken)
                    VALUES (?, ?, ?, ?, ?, ?)
                    """,
                    (
                        chat_id,
                        user_id,
                        username,
                        message_text,
                        violation_type,
                        action_taken,
                    ),
                )
                await conn.commit()
        except Exception as e:
            logger.error(f"记录违规行为失败: {e}")

    async def handle_bayes_spam(
        self,
        bot: Bot,
        message: types.Message,
        *,
        p_spam: float,
        source: str = "auto",
    ) -> bool:
        """贝叶斯/规则判定为广告：删消息、记日志、警告；满额后再踢出/封禁。"""
        from config.performance import SPAM_BAN_THRESHOLD, SPAM_ESCALATE_ACTION
        from services.group_admin.bayes_spam import spam_log
        from utils.moderation_actor import (
            log_message_sender_context,
            log_moderation_actor_resolution,
            resolve_moderation_actor,
        )

        chat_id = message.chat.id
        message_text = (message.text or message.caption or "").strip()
        log_message_sender_context(message, tag="handle_bayes_spam")
        actor = await resolve_moderation_actor(message, self)
        log_moderation_actor_resolution(message, actor, tag="handle_bayes_spam")

        if actor is None:
            return await self._handle_bot_only_spam(
                bot, message, chat_id=chat_id, message_text=message_text, p_spam=p_spam
            )

        user_id = actor.user_id
        username = actor.username
        mention = actor.mention
        is_tg_admin = await self.is_admin(bot, chat_id, user_id)
        if actor.via_guest_binding:
            guest_note = "（该访客/广告机器人已绑定此前触发用户，继续归责并计次。）"
        elif actor.via_guest_bot:
            guest_note = "（通过访客 AI 机器人发送，已归责于该用户。）"
        else:
            guest_note = ""

        if self.is_user_banned_in_chat(chat_id, user_id):
            notice = f"🚫 {mention} 已被封禁，本条广告已删除。"
            if actor.via_guest_bot and actor.bot_sender_id:
                bot_note = await self._remove_associated_spam_bot(
                    bot,
                    chat_id,
                    actor.bot_sender_id,
                    "封禁用户复犯广告",
                    use_ban=SPAM_ESCALATE_ACTION == "ban",
                )
                if bot_note:
                    notice += f" {bot_note}。"
            sent = await self._notify_spam_warning(bot, message, chat_id, notice)
            deleted = await self.delete_message(bot, chat_id, message.message_id)
            logger.info(
                "bayes spam 封禁用户复犯 chat_id=%s user=%s guest=%s binding=%s bot_sender=%s "
                "notice_sent=%s deleted=%s",
                chat_id,
                user_id,
                actor.via_guest_bot,
                actor.via_guest_binding,
                actor.bot_sender_id,
                sent,
                deleted,
            )
            if not sent:
                logger.error(
                    "封禁用户广告警告未发出 chat_id=%s user=%s",
                    chat_id,
                    user_id,
                )
            return True

        label = (
            spam_log.LABEL_SPAM
            if source == spam_log.SOURCE_MARKSPAM
            else spam_log.LABEL_MAYBE_SPAM
        )
        await spam_log.log_detection(
            chat_id=chat_id,
            message_id=message.message_id,
            user_id=user_id,
            username=username,
            message_text=message_text,
            p_spam=p_spam,
            label=label,
            source=source,
        )

        warn_n = await self.warn_user(
            bot, chat_id, user_id, "发送广告或垃圾信息（自动检测）"
        )
        threshold = max(1, SPAM_BAN_THRESHOLD)

        if warn_n >= threshold:
            reason = f"累计广告警告 {warn_n} 次"
            if is_tg_admin:
                ok = False
                action_text = "群管理员无法被机器人踢出/封禁"
            elif SPAM_ESCALATE_ACTION == "ban":
                ok = await self.ban_user(
                    bot, chat_id, user_id, reason, banned_by=bot.id
                )
                action_text = "已封禁" if ok else "封禁失败（请检查机器人权限）"
            else:
                ok = await self.kick_user(bot, chat_id, user_id, reason)
                action_text = "已踢出群组" if ok else "踢出失败（请检查机器人权限）"
            if actor.via_guest_bot and actor.bot_sender_id:
                bot_note = await self._remove_associated_spam_bot(
                    bot,
                    chat_id,
                    actor.bot_sender_id,
                    reason,
                    use_ban=SPAM_ESCALATE_ACTION == "ban",
                )
                if bot_note:
                    action_text = f"{action_text}；{bot_note}"
            notice = (
                f"🚫 {mention} 触发广告规则，"
                f"累计警告 {warn_n} 次（满 {threshold} 次），{action_text}。"
                "本条广告即将删除。"
            )
        else:
            remaining = threshold - warn_n
            notice = (
                f"⚠️ {mention} 触发广告规则，"
                f"第 {warn_n}/{threshold} 次警告，"
                f"再犯 {remaining} 次将{'封禁' if SPAM_ESCALATE_ACTION == 'ban' else '踢出'}。"
                "本条广告即将删除。"
            )
        if is_tg_admin:
            notice += "（发送者为群管理员，仍会删帖；满额后可能无法踢出/封禁该管理员。）"
        if guest_note:
            notice += guest_note

        sent = await self._notify_spam_warning(bot, message, chat_id, notice)
        deleted = await self.delete_message(bot, chat_id, message.message_id)
        if not deleted:
            logger.warning(
                "广告消息删除失败 chat_id=%s msg_id=%s",
                chat_id,
                message.message_id,
            )

        action = "贝叶斯删除并警告"
        if actor.via_guest_binding:
            action = "访客机器人广告(历史绑定)，归责用户并警告"
        elif actor.via_guest_bot:
            action = "访客机器人广告，归责用户并警告"
        await self.record_violation(
            chat_id, user_id, username, message_text, "spam", action
        )

        logger.info(
            "bayes spam 处置 chat_id=%s punish_user_id=%s guest=%s binding=%s "
            "bot_sender_id=%s p=%.3f warn=%s/%s notice_sent=%s deleted=%s text=%r",
            chat_id,
            user_id,
            actor.via_guest_bot,
            actor.via_guest_binding,
            actor.bot_sender_id,
            p_spam,
            warn_n,
            threshold,
            sent,
            deleted,
            message_text[:80],
        )
        if not sent:
            logger.error(
                "广告警告未发出 chat_id=%s user=%s，请检查机器人发消息权限",
                chat_id,
                user_id,
            )
        return True

    async def _handle_bot_only_spam(
        self,
        bot: Bot,
        message: types.Message,
        *,
        chat_id: int,
        message_text: str,
        p_spam: float,
    ) -> bool:
        """其他机器人发的广告：只删帖；无 guest_bot_caller_user 时无法定位真人。"""
        from config.performance import SPAM_ESCALATE_ACTION
        from services.group_admin.bayes_spam import spam_log
        from utils.moderation_actor import log_message_sender_context

        sender = message.from_user
        if not sender or not sender.is_bot:
            return False

        log_message_sender_context(message, tag="bot_only_spam")
        bot_name = sender.username or sender.first_name or str(sender.id)
        bot_note = await self._remove_associated_spam_bot(
            bot,
            chat_id,
            sender.id,
            "机器人发送广告",
            use_ban=SPAM_ESCALATE_ACTION == "ban",
        )
        notice = (
            f"🤖 已删除机器人 @{bot_name} 发送的广告内容。"
            "（未绑定真人，无法计次警告。）"
        )
        if bot_note:
            notice += f" {bot_note}。"
        sent = await self._notify_spam_warning(bot, message, chat_id, notice)
        deleted = await self.delete_message(bot, chat_id, message.message_id)
        await spam_log.log_detection(
            chat_id=chat_id,
            message_id=message.message_id,
            user_id=sender.id,
            username=bot_name,
            message_text=message_text,
            p_spam=p_spam,
            label=spam_log.LABEL_MAYBE_SPAM,
            source="bot_sender",
        )
        logger.info(
            "bayes spam 机器人消息 chat_id=%s bot_id=%s bot_username=%s "
            "guest_caller_id=None notice_sent=%s deleted=%s text=%r",
            chat_id,
            sender.id,
            bot_name,
            sent,
            deleted,
            message_text[:80],
        )
        return True
