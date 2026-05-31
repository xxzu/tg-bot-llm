"""Telegram 消息延迟自删工具。"""
from __future__ import annotations

import asyncio
import logging
from typing import Union

from aiogram import Bot
from aiogram.types import Message

logger = logging.getLogger(__name__)


async def _delete_after(message: Message, delay_sec: float, bot: Bot | None) -> None:
    await asyncio.sleep(delay_sec)
    try:
        if bot is not None:
            await bot.delete_message(message.chat.id, message.message_id)
        else:
            await message.delete()
    except Exception:
        pass


def schedule_message_delete(
    message: Message,
    delay_sec: float,
    *,
    bot: Bot | None = None,
) -> asyncio.Task:
    """
    在 delay_sec 秒后删除 message（fire-and-forget）。
    传入 bot 时走 delete_message(chat_id, msg_id)，否则 message.delete()。
    """
    if delay_sec <= 0:
        raise ValueError("delay_sec must be positive")
    return asyncio.create_task(_delete_after(message, delay_sec, bot))
