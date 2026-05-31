"""Moderation tools and @@MOD fallback compatibility tests."""
from __future__ import annotations

import json

import pytest

from services.moderation_actions import parse_and_strip_mod_tags
from services.moderation_tools import (
    ModerationToolContext,
    build_tools_system_addon,
    execute_tool,
)


class _DummyModerationPort:
    async def get_group_capabilities(self, chat_id):
        return {"can_moderate": True}

    async def get_group_context_text(self, chat_id, **kwargs):
        return "ok"

    async def check_text_violation(self, chat_id, text):
        return None

    async def execute_moderation(self, chat_id, action, target_user_id, **kwargs):
        return {
            "ok": True,
            "chat_id": chat_id,
            "action": action,
            "target_user_id": target_user_id,
        }


@pytest.mark.asyncio
async def test_telegram_moderate_accepts_target_user_id_without_reply():
    ctx = ModerationToolContext(
        chat_id=10,
        operator_user_id=20,
        requester_is_admin=True,
        reply_message_id=None,
        reply_target_user_id=None,
        reply_text=None,
        can_moderate=True,
    )
    out = await execute_tool(
        "telegram_moderate",
        {"action": "ban", "target_user_id": 123456},
        ctx,
        port=_DummyModerationPort(),
    )
    payload = json.loads(out)
    assert payload["ok"] is True
    assert payload["action"] == "ban"
    assert payload["target_user_id"] == 123456


def test_build_tools_system_addon_mentions_new_actions_and_target():
    ctx = ModerationToolContext(
        chat_id=10,
        operator_user_id=20,
        requester_is_admin=True,
        can_moderate=True,
    )
    text = build_tools_system_addon(ctx)
    assert "target_user_id" in text
    assert "unmute" in text
    assert "unban" in text


def test_parse_and_strip_mod_tags_supports_unmute_unban_colon_style():
    clean, actions = parse_and_strip_mod_tags(
        "收到 @@MOD:unmute@@ 以及 @@MOD:unban@@ 和 @@MOD:mute:24|测试@@"
    )
    assert "收到" in clean
    assert [a.action for a in actions] == ["unmute", "unban", "mute"]
    assert actions[2].arg == "24|测试"
