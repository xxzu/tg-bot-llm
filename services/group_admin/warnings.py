"""群管警告计数：MAX(warning_count) +1 写入 SQLite。"""
from __future__ import annotations

import logging
from datetime import datetime
from typing import Dict

import aiosqlite
from aiogram import Bot

from services.group_admin.repo import DB_FILE

logger = logging.getLogger(__name__)


class WarningsMixin:
    """GroupAdmin 警告能力 mixin。"""

    user_warnings: Dict[int, int]

    async def warn_user(
        self, bot: Bot, chat_id: int, user_id: int, reason: str = ""
    ) -> int:
        """警告用户，返回当前警告次数。"""
        try:
            async with aiosqlite.connect(DB_FILE) as conn:
                await conn.execute("PRAGMA journal_mode=WAL")
                await conn.execute("PRAGMA synchronous=NORMAL")
                async with conn.execute(
                    """
                    SELECT MAX(warning_count) FROM warnings
                    WHERE chat_id = ? AND user_id = ?
                    """,
                    (chat_id, user_id),
                ) as cursor:
                    row = await cursor.fetchone()
                    prev = row[0] if row and row[0] is not None else 0
                    warning_count = prev + 1

                await conn.execute(
                    """
                    DELETE FROM warnings WHERE chat_id = ? AND user_id = ?
                    """,
                    (chat_id, user_id),
                )
                await conn.execute(
                    """
                    INSERT INTO warnings (chat_id, user_id, warning_count, last_warning_at)
                    VALUES (?, ?, ?, ?)
                    """,
                    (chat_id, user_id, warning_count, datetime.now()),
                )
                await conn.commit()

            self.user_warnings[user_id] = warning_count
            logger.info(f"用户 {user_id} 收到警告 {warning_count} 次，原因: {reason}")
            return warning_count
        except Exception as e:
            logger.error(f"警告用户失败: {e}")
            return 0
