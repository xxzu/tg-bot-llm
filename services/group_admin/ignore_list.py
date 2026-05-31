"""群管忽略列表：机器人不回复被忽略用户。"""
from __future__ import annotations

import logging
from typing import Dict, List, Set

import aiosqlite

from services.group_admin.repo import DB_FILE

logger = logging.getLogger(__name__)


class IgnoreListMixin:
    """GroupAdmin 忽略用户能力 mixin。"""

    ignored_users: Dict[int, Set[int]]
    async_init_done: bool

    async def init_db(self):
        raise NotImplementedError

    def is_ignored(self, chat_id: int, user_id: int) -> bool:
        return user_id in self.ignored_users.get(chat_id, set())

    async def ignore_user(
        self, chat_id: int, user_id: int, ignored_by: int = 0
    ) -> bool:
        """忽略某个用户，机器人不再回复该用户的消息"""
        try:
            if not self.async_init_done:
                await self.init_db()

            async with aiosqlite.connect(DB_FILE) as conn:
                await conn.execute("PRAGMA journal_mode=WAL")
                await conn.execute("PRAGMA synchronous=NORMAL")
                cursor = await conn.execute(
                    "INSERT OR IGNORE INTO ignored_users (chat_id, user_id, ignored_by) VALUES (?, ?, ?)",
                    (chat_id, user_id, ignored_by),
                )
                await conn.commit()

            self.ignored_users.setdefault(chat_id, set()).add(user_id)
            added = (cursor.rowcount or 0) > 0
            logger.info(f"chat_id={chat_id} 已忽略用户: {user_id} (added={added})")
            return True
        except Exception as e:
            logger.error(f"忽略用户失败 chat_id={chat_id}, user_id={user_id}: {e}")
            return False

    async def unignore_user(self, chat_id: int, user_id: int) -> bool:
        """取消忽略某个用户"""
        try:
            if not self.async_init_done:
                await self.init_db()

            async with aiosqlite.connect(DB_FILE) as conn:
                await conn.execute("PRAGMA journal_mode=WAL")
                await conn.execute("PRAGMA synchronous=NORMAL")
                cursor = await conn.execute(
                    "DELETE FROM ignored_users WHERE chat_id = ? AND user_id = ?",
                    (chat_id, user_id),
                )
                await conn.commit()

            if chat_id in self.ignored_users:
                self.ignored_users[chat_id].discard(user_id)
                if not self.ignored_users[chat_id]:
                    self.ignored_users.pop(chat_id, None)

            removed = (cursor.rowcount or 0) > 0
            logger.info(
                f"chat_id={chat_id} 已取消忽略用户: {user_id} (removed={removed})"
            )
            return removed
        except Exception as e:
            logger.error(
                f"取消忽略用户失败 chat_id={chat_id}, user_id={user_id}: {e}"
            )
            return False

    async def list_ignored_users(self, chat_id: int) -> List[int]:
        """列出某个 chat 中被忽略的用户ID列表"""
        if not self.async_init_done:
            await self.init_db()

        return list(self.ignored_users.get(chat_id, set()))
