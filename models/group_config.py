"""Per-chat group feature toggles (SQLite in group_admin.db)."""
from __future__ import annotations

from dataclasses import dataclass
from typing import Dict, Optional

import aiosqlite

from services.group_admin.repo import DB_FILE

# feature keys used in callbacks / DB columns
FEATURE_KEYS = (
    "ai_reply",
    "bayes_spam",
    "vl_image_mod",
    "ai_mod_tools",
    "delete_service_messages",
    "bot_guard",
    "agent_web_tools",
)

FEATURE_LABELS = {
    "ai_reply": "AI 回复",
    "bayes_spam": "贝叶斯广告",
    "vl_image_mod": "VL 图片审核",
    "ai_mod_tools": "AI 群管工具",
    "delete_service_messages": "删除服务消息",
    "bot_guard": "机器人管控",
    "agent_web_tools": "网络检索",
}


@dataclass
class GroupConfig:
    chat_id: int
    ai_reply: bool = True
    bayes_spam: bool = True
    vl_image_mod: bool = True
    ai_mod_tools: bool = True
    delete_service_messages: bool = False
    bot_guard: bool = True
    agent_web_tools: bool = True

    def toggle(self, key: str) -> bool:
        if not hasattr(self, key):
            raise ValueError(key)
        new_val = not getattr(self, key)
        setattr(self, key, new_val)
        return new_val


_cache: Dict[int, GroupConfig] = {}


async def init_group_config_db() -> None:
    DB_FILE.parent.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(DB_FILE) as conn:
        await conn.execute("PRAGMA journal_mode=WAL")
        await conn.execute(
            """
            CREATE TABLE IF NOT EXISTS group_config (
                chat_id INTEGER PRIMARY KEY,
                ai_reply INTEGER DEFAULT 1,
                bayes_spam INTEGER DEFAULT 1,
                vl_image_mod INTEGER DEFAULT 1,
                ai_mod_tools INTEGER DEFAULT 1,
                delete_service_messages INTEGER DEFAULT 0,
                bot_guard INTEGER DEFAULT 1,
                agent_web_tools INTEGER DEFAULT 1
            )
            """
        )
        # 兼容老库：缺列时补上
        async with conn.execute("PRAGMA table_info(group_config)") as cur:
            cols = {row[1] for row in await cur.fetchall()}
        if "bot_guard" not in cols:
            await conn.execute(
                "ALTER TABLE group_config ADD COLUMN bot_guard INTEGER DEFAULT 1"
            )
        if "agent_web_tools" not in cols:
            await conn.execute(
                "ALTER TABLE group_config ADD COLUMN agent_web_tools INTEGER DEFAULT 1"
            )
        await conn.commit()


def _row_to_config(chat_id: int, row) -> GroupConfig:
    if row is None:
        return GroupConfig(chat_id=chat_id)
    return GroupConfig(
        chat_id=chat_id,
        ai_reply=bool(row[0]),
        bayes_spam=bool(row[1]),
        vl_image_mod=bool(row[2]),
        ai_mod_tools=bool(row[3]),
        delete_service_messages=bool(row[4]),
        bot_guard=bool(row[5]),
        agent_web_tools=bool(row[6]) if len(row) > 6 else True,
    )


async def get_group_config(chat_id: int) -> GroupConfig:
    if chat_id in _cache:
        return _cache[chat_id]
    async with aiosqlite.connect(DB_FILE) as conn:
        async with conn.execute(
            """
            SELECT ai_reply, bayes_spam, vl_image_mod, ai_mod_tools,
                   delete_service_messages, bot_guard, agent_web_tools
            FROM group_config WHERE chat_id = ?
            """,
            (chat_id,),
        ) as cur:
            row = await cur.fetchone()
    cfg = _row_to_config(chat_id, row)
    _cache[chat_id] = cfg
    return cfg


async def save_group_config(cfg: GroupConfig) -> None:
    async with aiosqlite.connect(DB_FILE) as conn:
        await conn.execute(
            """
            INSERT INTO group_config (
                chat_id, ai_reply, bayes_spam, vl_image_mod, ai_mod_tools,
                delete_service_messages, bot_guard, agent_web_tools
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(chat_id) DO UPDATE SET
                ai_reply=excluded.ai_reply,
                bayes_spam=excluded.bayes_spam,
                vl_image_mod=excluded.vl_image_mod,
                ai_mod_tools=excluded.ai_mod_tools,
                delete_service_messages=excluded.delete_service_messages,
                bot_guard=excluded.bot_guard,
                agent_web_tools=excluded.agent_web_tools
            """,
            (
                cfg.chat_id,
                int(cfg.ai_reply),
                int(cfg.bayes_spam),
                int(cfg.vl_image_mod),
                int(cfg.ai_mod_tools),
                int(cfg.delete_service_messages),
                int(cfg.bot_guard),
                int(cfg.agent_web_tools),
            ),
        )
        await conn.commit()
    _cache[cfg.chat_id] = cfg


async def toggle_feature(chat_id: int, key: str) -> GroupConfig:
    cfg = await get_group_config(chat_id)
    cfg.toggle(key)
    await save_group_config(cfg)
    return cfg


async def is_ai_reply_enabled(chat_id: int) -> bool:
    from config import performance as perf

    if not perf.GROUP_AI_REPLY_ENABLED:
        return False
    cfg = await get_group_config(chat_id)
    return cfg.ai_reply


async def is_bayes_enabled(chat_id: int) -> bool:
    from config import performance as perf

    if not perf.BAYES_SPAM_ENABLED:
        return False
    cfg = await get_group_config(chat_id)
    return cfg.bayes_spam


async def is_vl_image_mod_enabled(chat_id: int) -> bool:
    from config.group_image_moderation import GROUP_IMAGE_MOD_ENABLED

    if not GROUP_IMAGE_MOD_ENABLED:
        return False
    cfg = await get_group_config(chat_id)
    return cfg.vl_image_mod


async def is_ai_mod_tools_enabled(chat_id: int) -> bool:
    from config import performance as perf

    if not perf.GROUP_MOD_TOOLS_ENABLED:
        return False
    cfg = await get_group_config(chat_id)
    return cfg.ai_mod_tools


async def is_delete_service_messages_enabled(chat_id: int) -> bool:
    cfg = await get_group_config(chat_id)
    return cfg.delete_service_messages


async def is_bot_guard_enabled(chat_id: int) -> bool:
    from config import performance as perf

    if not perf.BOT_GUARD_ENABLED:
        return False
    cfg = await get_group_config(chat_id)
    return cfg.bot_guard


async def is_agent_web_tools_enabled(chat_id: int, *, chat_type: str = "group") -> bool:
    from config import performance as perf

    if not perf.WEBSEARCH_ENABLED and not perf.WEBFETCH_ENABLED:
        return False
    if chat_type == "private":
        return True
    cfg = await get_group_config(chat_id)
    return cfg.agent_web_tools
