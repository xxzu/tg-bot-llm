"""Basic unit tests for new modules."""
from __future__ import annotations

import asyncio
import tempfile
from pathlib import Path
from unittest.mock import patch

import pytest


@pytest.mark.asyncio
async def test_group_config_defaults():
    from models import group_config as gc

    with tempfile.TemporaryDirectory() as tmp:
        db_path = Path(tmp) / "test.db"
        with patch.object(gc, "DB_FILE", db_path):
            gc._cache.clear()
            await gc.init_group_config_db()
            cfg = await gc.get_group_config(12345)
            assert cfg.ai_reply is True
            assert cfg.delete_service_messages is False
            cfg.bayes_spam = False
            await gc.save_group_config(cfg)
            cfg2 = await gc.get_group_config(12345)
            assert cfg2.bayes_spam is False


@pytest.mark.asyncio
async def test_message_cache_roundtrip():
    from middleware import message_cache as mc

    with tempfile.TemporaryDirectory() as tmp:
        db_path = Path(tmp) / "cache.db"
        with patch.object(mc, "CACHE_DB", db_path):
            await mc.init_message_cache_db()
            await mc.cache_message(1, 100, 10, "hello world")
            await mc.cache_message(1, 101, 11, "test message")
            rows = await mc.get_recent_messages(1, limit=10)
            assert len(rows) == 2
            hits = await mc.search_messages(1, "hello")
            assert len(hits) == 1


@pytest.mark.asyncio
async def test_quotes_add_and_random():
    from services import quotes as q

    with tempfile.TemporaryDirectory() as tmp:
        db_path = Path(tmp) / "quotes.db"
        with patch.object(q, "QUOTES_DB", db_path):
            await q.init_quotes_db()
            await q.add_quote(99, "test quote", author_name="Alice")
            assert await q.quote_count(99) == 1
            item = await q.random_quote(99)
            assert item["text"] == "test quote"


@pytest.mark.asyncio
async def test_coins_award_and_spend():
    from services import coins as c

    with tempfile.TemporaryDirectory() as tmp:
        db_path = Path(tmp) / "coins.db"
        with patch.object(c, "COINS_DB", db_path):
            await c.init_coins_db()
            await c.add_coins(1, 2, 10)
            assert await c.get_balance(1, 2) == 10
            assert await c.spend_coins(1, 2, 5) is True
            assert await c.get_balance(1, 2) == 5


def test_reload_performance():
    from config.reload import reload_runtime_settings

    names = reload_runtime_settings()
    assert "config.performance" in names


@pytest.mark.asyncio
async def test_bot_guard_tables_and_whitelist():
    from services.group_admin import bot_guard as bg_mod
    from services.group_admin.bot_guard import BotGuardService

    with tempfile.TemporaryDirectory() as tmp:
        db_path = Path(tmp) / "group_admin.db"
        with patch.object(bg_mod, "DB_FILE", db_path):
            svc = BotGuardService()
            await svc.init()
            assert svc.is_whitelisted(1, 42) is False
            await svc.add_whitelist(1, 42, "AdBot", added_by=99)
            assert svc.is_whitelisted(1, 42) is True
            assert 42 in svc.list_whitelist(1)
            # 持久化 + pending 表存在性：记录一条到期为过去的待检查
            await svc._upsert_pending(1, 7, "Spammer", due_time=0.0)
            rows = await svc.list_pending_rows(1)
            assert any(r["bot_id"] == 7 for r in rows)
            assert await svc.remove_whitelist(1, 42) is True
            assert svc.is_whitelisted(1, 42) is False
