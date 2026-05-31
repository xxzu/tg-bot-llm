"""统一初始化所有 SQLite 数据库。"""
from __future__ import annotations

from middleware.message_cache import init_message_cache_db
from models.database import init_db
from models.group_config import init_group_config_db
from services.coins import init_coins_db
from services.group_admin import group_admin
from services.group_admin.bot_guard import bot_guard
from services.quotes import init_quotes_db


async def init_all_databases() -> None:
    """启动时一次性初始化全部持久化存储。"""
    await init_db()
    await group_admin.init_db()
    await init_group_config_db()
    await init_message_cache_db()
    await init_quotes_db()
    await init_coins_db()
    await bot_guard.init()
