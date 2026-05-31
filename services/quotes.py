"""Quote storage for /q commands."""
from __future__ import annotations

from pathlib import Path
from typing import List, Optional

import aiosqlite

QUOTES_DB = Path(__file__).resolve().parents[1] / "data" / "quotes.db"


async def init_quotes_db() -> None:
    QUOTES_DB.parent.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(QUOTES_DB) as conn:
        await conn.execute("PRAGMA journal_mode=WAL")
        await conn.execute(
            """
            CREATE TABLE IF NOT EXISTS quotes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                chat_id INTEGER NOT NULL,
                author_id INTEGER,
                author_name TEXT,
                text TEXT NOT NULL,
                created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
            )
            """
        )
        await conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_quotes_chat ON quotes(chat_id)"
        )
        await conn.commit()


async def add_quote(
    chat_id: int,
    text: str,
    author_id: Optional[int] = None,
    author_name: str = "",
) -> int:
    text = (text or "").strip()
    if not text:
        raise ValueError("empty quote")
    async with aiosqlite.connect(QUOTES_DB) as conn:
        cur = await conn.execute(
            """
            INSERT INTO quotes (chat_id, author_id, author_name, text)
            VALUES (?, ?, ?, ?)
            """,
            (chat_id, author_id, author_name, text[:4000]),
        )
        await conn.commit()
        return cur.lastrowid or 0


async def random_quote(chat_id: int) -> Optional[dict]:
    async with aiosqlite.connect(QUOTES_DB) as conn:
        conn.row_factory = aiosqlite.Row
        async with conn.execute(
            """
            SELECT id, author_name, text FROM quotes
            WHERE chat_id = ?
            ORDER BY RANDOM() LIMIT 1
            """,
            (chat_id,),
        ) as cur:
            row = await cur.fetchone()
    return dict(row) if row else None


async def quote_count(chat_id: int) -> int:
    async with aiosqlite.connect(QUOTES_DB) as conn:
        async with conn.execute(
            "SELECT COUNT(*) FROM quotes WHERE chat_id = ?", (chat_id,)
        ) as cur:
            row = await cur.fetchone()
    return int(row[0]) if row else 0


async def list_quotes_brief(chat_id: int, limit: int = 5) -> List[dict]:
    async with aiosqlite.connect(QUOTES_DB) as conn:
        conn.row_factory = aiosqlite.Row
        async with conn.execute(
            """
            SELECT id, author_name, text FROM quotes
            WHERE chat_id = ?
            ORDER BY id DESC LIMIT ?
            """,
            (chat_id, limit),
        ) as cur:
            rows = await cur.fetchall()
    return [dict(r) for r in rows]
