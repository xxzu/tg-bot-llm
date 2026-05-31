"""群聊触发策略（纯规则，无 Telegram API）。"""
from __future__ import annotations

from config.performance import FOLLOW_UP_MAX_USER_TURNS, FOLLOW_UP_WINDOW_SEC
from services.application.dto import IncomingChatContext
from utils.follow_up_tracker import is_follow_up_eligible


def evaluate_group_trigger(ctx: IncomingChatContext) -> bool:
    if ctx.chat_type not in ("group", "supergroup"):
        return True
    if ctx.is_reply_to_bot:
        return True
    if ctx.is_mention and (ctx.message_text or ctx.has_voice):
        return True
    if ctx.has_wake_word:
        return True
    if ctx.is_follow_up:
        return True
    if is_follow_up_eligible(
        ctx.chat_id,
        ctx.user_id,
        window_sec=FOLLOW_UP_WINDOW_SEC,
        max_user_turns=FOLLOW_UP_MAX_USER_TURNS,
    ):
        return True
    return False
