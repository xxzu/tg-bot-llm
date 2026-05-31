"""
将模型流式输出实时更新到 Telegram 占位消息。
"""
import asyncio
import time
from typing import AsyncIterator, List

from aiogram.exceptions import TelegramBadRequest
from aiogram.enums import ParseMode
from aiogram.types import Message

from config.performance import (
    STREAM_EDIT_INTERVAL_SEC,
    STREAM_SPLIT_THRESHOLD,
    TYPING_KEEPALIVE_INTERVAL_SEC,
)
from config.text import pick_thinking_status
from services.moderation_actions import parse_and_strip_mod_tags
from utils.telegram_text import EMPTY_REPLY_FALLBACK, ensure_telegram_text, prepare_telegram_body
from utils.typing_keepalive import typing_keepalive


async def _edit_placeholder(placeholder: Message, text: str) -> bool:
    body, parse_mode = prepare_telegram_body(text)
    if not body.strip():
        return False
    try:
        if parse_mode == "HTML":
            await placeholder.edit_text(
                body,
                parse_mode=ParseMode.HTML,
                disable_web_page_preview=True,
            )
        else:
            await placeholder.edit_text(body, disable_web_page_preview=True)
        return True
    except TelegramBadRequest:
        return False


async def _send_text_part(message: Message, text: str, *, use_reply: bool) -> None:
    body, parse_mode = prepare_telegram_body(text)
    send = message.reply if use_reply else message.answer
    if parse_mode == "HTML":
        await send(
            body,
            parse_mode=ParseMode.HTML,
            disable_web_page_preview=True,
        )
    else:
        await send(body, disable_web_page_preview=True)


def _split_for_stream(text: str, threshold: int) -> List[str]:
    """按行优先拆成 <=4096 的块；首块尽量接近 threshold。"""
    content = ensure_telegram_text(text)
    if len(content) <= threshold:
        return [content]

    lines = content.split("\n")
    chunks: List[str] = []
    chunk = ""
    first_limit = threshold

    for line in lines:
        limit = first_limit if not chunks else 4096
        candidate = f"{chunk}{line}\n" if chunk else line + "\n"
        if len(candidate.rstrip("\n")) > limit and chunk:
            chunks.append(chunk.rstrip())
            chunk = line + "\n"
            first_limit = 4096
        else:
            chunk = candidate

    if chunk.strip():
        chunks.append(chunk.rstrip())
    return chunks or [content[:4096]]


async def _finalize_stream(
    message: Message,
    placeholder: Message,
    full: str,
) -> None:
    chunks = _split_for_stream(full, STREAM_SPLIT_THRESHOLD)
    await _edit_placeholder(placeholder, chunks[0][:4096])
    for part in chunks[1:]:
        await asyncio.sleep(0.3)
        await _send_text_part(message, part[:4096], use_reply=False)


async def stream_to_telegram_message(
    message: Message,
    text_chunks: AsyncIterator[str],
) -> str:
    """
    用占位消息展示流式生成；返回完整文本（已 strip，可能为空）。
    超过 STREAM_SPLIT_THRESHOLD 时自动分多条发送。
    """
    placeholder = await message.reply(pick_thinking_status())
    full = ""
    last_edit = 0.0
    first_edit = True
    bot = message.bot
    chat_id = message.chat.id

    async with typing_keepalive(
        bot,
        chat_id,
        interval_sec=TYPING_KEEPALIVE_INTERVAL_SEC,
    ):
        try:
            async for piece in text_chunks:
                if not piece:
                    continue
                full += piece
                if not full.strip():
                    continue
                now = time.monotonic()
                if not first_edit and now - last_edit < STREAM_EDIT_INTERVAL_SEC:
                    continue
                preview = full[:4096]
                if len(full) <= STREAM_SPLIT_THRESHOLD:
                    await _edit_placeholder(placeholder, preview)
                last_edit = now
                first_edit = False
        except TimeoutError:
            # 首个 token 超时（见 invoker.iter_chat）：清掉占位“思考中”，
            # 交由上层 except 分支统一回复超时提示，避免无限挂起。
            if not full.strip():
                try:
                    await placeholder.delete()
                except TelegramBadRequest:
                    pass
            raise

    full, _ = parse_and_strip_mod_tags(full)
    full = full.strip()
    if full:
        if len(full) > STREAM_SPLIT_THRESHOLD:
            await _finalize_stream(message, placeholder, full)
        else:
            await _edit_placeholder(placeholder, full[:4096])
    else:
        try:
            await placeholder.delete()
        except TelegramBadRequest:
            pass

    return full


async def stream_to_telegram_message_or_fallback(
    message: Message,
    text_chunks: AsyncIterator[str],
) -> str:
    """流式展示；若无任何正文则发送兜底文案。"""
    full = await stream_to_telegram_message(message, text_chunks)
    if full.strip():
        return full
    fallback = EMPTY_REPLY_FALLBACK
    await message.reply(fallback)
    return fallback
