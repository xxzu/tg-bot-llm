"""Group coins: random earn on messages, spend for custom system role."""
from __future__ import annotations

import logging
import random
import time
from collections import defaultdict
from pathlib import Path
from typing import Tuple

import aiosqlite
from aiogram.types import Message

from utils.auto_delete import schedule_message_delete
from config.performance import (
    COINS_AWARD_CHANCE,
    COINS_AWARD_COOLDOWN_SEC,
    COINS_AWARD_MAX,
    COINS_AWARD_MIN,
    COINS_BUYROLE_COST,
    COINS_NOTICE_AUTODELETE_SEC,
    COINS_NOTIFY,
)

logger = logging.getLogger(__name__)

COINS_DB = Path(__file__).resolve().parents[1] / "data" / "coins.db"

# 中奖冷却（内存态，按 (chat_id, user_id)，使用 monotonic 时钟）
_last_award_at: dict[Tuple[int, int], float] = defaultdict(float)


async def init_coins_db() -> None:
    COINS_DB.parent.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(COINS_DB) as conn:
        await conn.execute("PRAGMA journal_mode=WAL")
        await conn.execute(
            """
            CREATE TABLE IF NOT EXISTS user_coins (
                chat_id INTEGER NOT NULL,
                user_id INTEGER NOT NULL,
                balance INTEGER DEFAULT 0,
                PRIMARY KEY (chat_id, user_id)
            )
            """
        )
        await conn.commit()


async def get_balance(chat_id: int, user_id: int) -> int:
    async with aiosqlite.connect(COINS_DB) as conn:
        async with conn.execute(
            "SELECT balance FROM user_coins WHERE chat_id = ? AND user_id = ?",
            (chat_id, user_id),
        ) as cur:
            row = await cur.fetchone()
    return int(row[0]) if row else 0


async def add_coins(chat_id: int, user_id: int, amount: int) -> int:
    if amount <= 0:
        return await get_balance(chat_id, user_id)
    async with aiosqlite.connect(COINS_DB) as conn:
        await conn.execute(
            """
            INSERT INTO user_coins (chat_id, user_id, balance)
            VALUES (?, ?, ?)
            ON CONFLICT(chat_id, user_id) DO UPDATE SET balance = balance + ?
            """,
            (chat_id, user_id, amount, amount),
        )
        await conn.commit()
    return await get_balance(chat_id, user_id)


async def spend_coins(chat_id: int, user_id: int, amount: int) -> bool:
    bal = await get_balance(chat_id, user_id)
    if bal < amount:
        return False
    async with aiosqlite.connect(COINS_DB) as conn:
        await conn.execute(
            """
            UPDATE user_coins SET balance = balance - ?
            WHERE chat_id = ? AND user_id = ? AND balance >= ?
            """,
            (amount, chat_id, user_id, amount),
        )
        await conn.commit()
    return True


async def maybe_award_coins(message: Message) -> None:
    if message.chat.type not in ("group", "supergroup"):
        return
    if not message.from_user or message.from_user.is_bot:
        return
    chat_id = message.chat.id
    user_id = message.from_user.id
    key = (chat_id, user_id)
    # 冷却作用于「中奖」本身：限制刷屏，同时抑制金币通胀
    now = time.monotonic()
    if now - _last_award_at[key] < COINS_AWARD_COOLDOWN_SEC:
        return
    if random.random() > COINS_AWARD_CHANCE:
        return
    amount = random.randint(COINS_AWARD_MIN, COINS_AWARD_MAX)
    balance = await add_coins(chat_id, user_id, amount)
    _last_award_at[key] = now
    if COINS_NOTIFY:
        try:
            notice = await message.reply(
                f"🪙 +{amount} 喵币（余额 {balance}）",
                disable_notification=True,
            )
            if COINS_NOTICE_AUTODELETE_SEC > 0:
                schedule_message_delete(notice, COINS_NOTICE_AUTODELETE_SEC)
        except Exception:
            logger.exception("coins notify failed")


def buyrole_cost() -> int:
    return COINS_BUYROLE_COST
