"""Telegram 命令参数解析。"""
from __future__ import annotations

from typing import Optional, Tuple

from aiogram.types import Message, User


def split_command(text: str | None) -> Tuple[str, list[str]]:
    """将 `/cmd arg1 arg2` 拆为 (command, args)。"""
    parts = (text or "").split()
    if not parts:
        return "", []
    cmd = parts[0].split("@", 1)[0]
    return cmd, parts[1:]


def target_from_reply(message: Message) -> Tuple[Optional[int], Optional[User]]:
    """从回复消息解析目标用户，返回 (user_id, user)。"""
    if message.reply_to_message and message.reply_to_message.from_user:
        user = message.reply_to_message.from_user
        return user.id, user
    return None, None


def trailing_reason(args: list[str], *, skip_first: int = 0) -> str:
    """命令参数中跳过前 skip_first 个 token 后，剩余部分作为原因文本。"""
    return " ".join(args[skip_first:]).strip()
