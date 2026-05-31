"""Cache recent group messages to SQLite for wordcloud / history search."""
from __future__ import annotations

import logging
import time
from pathlib import Path

import aiosqlite
from aiogram import BaseMiddleware
from aiogram.types import Message, TelegramObject

from config.performance import (
    MESSAGE_CACHE_MAX_PER_CHAT,
    MESSAGE_CACHE_RETENTION_DAYS,
)
from services.coins import maybe_award_coins

logger = logging.getLogger(__name__)

CACHE_DB = Path(__file__).resolve().parents[1] / "data" / "message_cache.db"


async def init_message_cache_db() -> None:
    CACHE_DB.parent.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(CACHE_DB) as conn:
        await conn.execute("PRAGMA journal_mode=WAL")
        await conn.execute(
            """
            CREATE TABLE IF NOT EXISTS message_cache (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                chat_id INTEGER NOT NULL,
                user_id INTEGER NOT NULL,
                message_id INTEGER NOT NULL,
                text TEXT,
                created_at REAL NOT NULL
            )
            """
        )
        await conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_msg_cache_chat ON message_cache(chat_id, created_at DESC)"
        )
        await conn.commit()


async def cache_message(
    chat_id: int,
    user_id: int,
    message_id: int,
    text: str,
) -> None:
    text = (text or "").strip()
    if not text:
        return
    now = time.time()
    async with aiosqlite.connect(CACHE_DB) as conn:
        await conn.execute(
            """
            INSERT INTO message_cache (chat_id, user_id, message_id, text, created_at)
            VALUES (?, ?, ?, ?, ?)
            """,
            (chat_id, user_id, message_id, text[:4000], now),
        )
        cutoff = now - MESSAGE_CACHE_RETENTION_DAYS * 86400
        await conn.execute("DELETE FROM message_cache WHERE created_at < ?", (cutoff,))
        await conn.execute(
            """
            DELETE FROM message_cache WHERE id IN (
                SELECT id FROM message_cache
                WHERE chat_id = ?
                ORDER BY created_at DESC
                LIMIT -1 OFFSET ?
            )
            """,
            (chat_id, MESSAGE_CACHE_MAX_PER_CHAT),
        )
        await conn.commit()


async def get_recent_messages(chat_id: int, limit: int = 200) -> list[dict]:
    async with aiosqlite.connect(CACHE_DB) as conn:
        conn.row_factory = aiosqlite.Row
        async with conn.execute(
            """
            SELECT user_id, message_id, text, created_at
            FROM message_cache
            WHERE chat_id = ?
            ORDER BY created_at DESC
            LIMIT ?
            """,
            (chat_id, limit),
        ) as cur:
            rows = await cur.fetchall()
    return [dict(r) for r in rows]


async def search_messages(chat_id: int, query: str, limit: int = 20) -> list[dict]:
    q = (query or "").strip()
    if not q:
        return []
    pattern = f"%{q}%"
    async with aiosqlite.connect(CACHE_DB) as conn:
        conn.row_factory = aiosqlite.Row
        async with conn.execute(
            """
            SELECT user_id, message_id, text, created_at
            FROM message_cache
            WHERE chat_id = ? AND text LIKE ?
            ORDER BY created_at DESC
            LIMIT ?
            """,
            (chat_id, pattern, limit),
        ) as cur:
            rows = await cur.fetchall()
    return [dict(r) for r in rows]


class MessageCacheMiddleware(BaseMiddleware):
    async def __call__(self, handler, event: TelegramObject, data: dict):
        if isinstance(event, Message):
            msg: Message = event
            if msg.chat.type in ("group", "supergroup") and msg.from_user and not msg.from_user.is_bot:
                text = msg.text or msg.caption or ""
                if text and not text.startswith("/"):
                    try:
                        await cache_message(
                            msg.chat.id,
                            msg.from_user.id,
                            msg.message_id,
                            text,
                        )
                        await maybe_award_coins(msg)
                    except Exception:
                        logger.exception("message cache / coins failed")
        return await handler(event, data)
