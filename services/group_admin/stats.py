"""群管违规统计查询。"""
from __future__ import annotations

import logging
from datetime import datetime, timedelta
from typing import Dict

import aiosqlite

from services.group_admin.repo import DB_FILE

logger = logging.getLogger(__name__)


class StatsMixin:
    """GroupAdmin 违规统计 mixin。"""

    async def get_violation_stats(self, chat_id: int, days: int = 7) -> Dict:
        """获取违规统计"""
        try:
            async with aiosqlite.connect(DB_FILE) as conn:
                await conn.execute("PRAGMA journal_mode=WAL")
                await conn.execute("PRAGMA synchronous=NORMAL")
                since_date = datetime.now() - timedelta(days=days)

                async with conn.execute(
                    """
                    SELECT violation_type, COUNT(*) as count
                    FROM violations
                    WHERE chat_id = ? AND created_at >= ?
                    GROUP BY violation_type
                    """,
                    (chat_id, since_date),
                ) as cursor:
                    stats = {row[0]: row[1] for row in await cursor.fetchall()}

                async with conn.execute(
                    """
                    SELECT COUNT(*) FROM violations
                    WHERE chat_id = ? AND created_at >= ?
                    """,
                    (chat_id, since_date),
                ) as cursor:
                    total = (await cursor.fetchone())[0]

                return {
                    "total": total,
                    "scam": stats.get("scam", 0),
                    "porno": stats.get("porno", 0),
                    "spam": stats.get("spam", 0),
                    "days": days,
                }
        except Exception as e:
            logger.error(f"获取违规统计失败: {e}")
            return {"total": 0, "scam": 0, "porno": 0, "spam": 0, "days": days}
