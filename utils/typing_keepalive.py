"""流式/工具调用期间持续发送 typing action。"""
from __future__ import annotations

import asyncio
from contextlib import asynccontextmanager
from typing import AsyncIterator

from aiogram import Bot


@asynccontextmanager
async def typing_keepalive(
    bot: Bot,
    chat_id: int,
    *,
    interval_sec: float = 4.0,
) -> AsyncIterator[None]:
    stop = asyncio.Event()

    async def _loop() -> None:
        while not stop.is_set():
            try:
                await bot.send_chat_action(chat_id, action="typing")
            except Exception:
                pass
            try:
                await asyncio.wait_for(stop.wait(), timeout=interval_sec)
            except asyncio.TimeoutError:
                continue

    task = asyncio.create_task(_loop())
    try:
        yield
    finally:
        stop.set()
        task.cancel()
        try:
            await task
        except asyncio.CancelledError:
            pass
