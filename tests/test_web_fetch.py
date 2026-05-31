"""Tests for web fetch and agent web tool registration."""
from __future__ import annotations

from unittest.mock import AsyncMock, patch

import pytest


def test_validate_url_blocks_bad_schemes():
    from services.web_fetch import _validate_url

    _, err = _validate_url("file:///etc/passwd")
    assert err is not None
    _, err = _validate_url("javascript:alert(1)")
    assert err is not None


def test_validate_url_requires_http():
    from services.web_fetch import _validate_url

    url, err = _validate_url("https://example.com/page")
    assert err is None
    assert url == "https://example.com/page"


@pytest.mark.asyncio
async def test_fetch_url_telegram_blocked():
    from services.web_fetch import fetch_url

    result = await fetch_url("https://t.me/somechannel/123")
    assert result["error"]
    assert "t.me" in result["error"]


@pytest.mark.asyncio
async def test_fetch_url_static_mock():
    from services import web_fetch as wf

    html = "<html><head><title>Test</title></head><body><p>" + ("hello " * 50) + "</p></body></html>"

    class FakeResp:
        status_code = 200
        url = "https://example.com/"
        headers = {"content-type": "text/html"}
        text = html

    async def fake_get(url, headers=None):
        return FakeResp()

    class FakeClient:
        def __init__(self, *a, **kw):
            pass

        async def __aenter__(self):
            return self

        async def __aexit__(self, *a):
            return False

        get = AsyncMock(side_effect=fake_get)

    with patch.object(wf, "AGENT_CRAWL_API_URL", ""):
        with patch("httpx.AsyncClient", FakeClient):
            result = await wf.fetch_url("https://example.com/")
    assert result.get("content")
    assert result["method"] == "static"
    assert not result.get("error") or len(result["content"]) > 0


def test_build_agent_tools_respects_webfetch_disabled():
    from services.agent_tools import build_agent_tools_schema

    with patch("services.agent_tools.WEBFETCH_ENABLED", False):
        with patch("services.agent_tools.WEBSEARCH_ENABLED", True):
            names = [
                t["function"]["name"]
                for t in build_agent_tools_schema(chat_type="private")
            ]
    assert "websearch" in names
    assert "webfetch" not in names
    assert "ask_user" in names


def test_build_agent_tools_excludes_web_when_toggle_off():
    from services.agent_tools import build_agent_tools_schema

    names = [
        t["function"]["name"]
        for t in build_agent_tools_schema(
            chat_type="group", include_web_tools=False
        )
    ]
    assert "websearch" not in names
    assert "webfetch" not in names
    assert "search_group_history" in names


@pytest.mark.asyncio
async def test_group_config_agent_web_tools_toggle():
    import tempfile
    from pathlib import Path
    from unittest.mock import patch

    from models import group_config as gc

    with tempfile.TemporaryDirectory() as tmp:
        db_path = Path(tmp) / "test.db"
        with patch.object(gc, "DB_FILE", db_path):
            gc._cache.clear()
            await gc.init_group_config_db()
            cfg = await gc.get_group_config(999)
            assert cfg.agent_web_tools is True
            cfg.agent_web_tools = False
            await gc.save_group_config(cfg)
            enabled = await gc.is_agent_web_tools_enabled(999, chat_type="group")
            assert enabled is False
