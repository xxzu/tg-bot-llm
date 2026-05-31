"""Group admin warning count and spam ban threshold tests."""
from __future__ import annotations

import tempfile
from contextlib import ExitStack
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

import pytest

_DB_PATCH_TARGETS = (
    "services.group_admin.repo.DB_FILE",
    "services.group_admin.manager.DB_FILE",
    "services.group_admin.warnings.DB_FILE",
    "services.group_admin.spam_handler.DB_FILE",
    "services.group_admin.enforcement.DB_FILE",
)


def _patch_db(db_path: Path):
    stack = ExitStack()
    for target in _DB_PATCH_TARGETS:
        stack.enter_context(patch(target, db_path))
    return stack


def _make_message(*, chat_id: int, user_id: int, text: str = "加微信刷单"):
    user = SimpleNamespace(
        id=user_id,
        username="spammer",
        first_name="Spam",
        last_name=None,
        is_bot=False,
    )
    chat = SimpleNamespace(id=chat_id, type="supergroup")
    return SimpleNamespace(
        chat=chat,
        from_user=user,
        message_id=100,
        text=text,
        caption=None,
        reply_to_message=None,
        guest_bot_caller_user=None,
        sender_chat=None,
    )


@pytest.mark.asyncio
async def test_warn_user_max_count_accumulates():
    """MAX(warning_count)+1 逻辑：连续警告应返回 1、2、3。"""
    from services.group_admin.manager import GroupAdmin

    with tempfile.TemporaryDirectory() as tmp:
        db_path = Path(tmp) / "group_admin.db"
        with _patch_db(db_path):
            admin = GroupAdmin()
            await admin.init_db()
            bot = AsyncMock()
            chat_id, user_id = 1, 42

            for expected in (1, 2, 3):
                count = await admin.warn_user(bot, chat_id, user_id, f"warn-{expected}")
                assert count == expected


@pytest.mark.asyncio
async def test_spam_handler_bans_at_threshold():
    """累计警告达 SPAM_BAN_THRESHOLD 时 handle_bayes_spam 走封禁路径。"""
    from services.group_admin.manager import GroupAdmin
    from utils.moderation_actor import ModerationActor

    with tempfile.TemporaryDirectory() as tmp:
        db_path = Path(tmp) / "group_admin.db"
        with _patch_db(db_path):
            admin = GroupAdmin()
            await admin.init_db()

            chat_id, user_id = 99, 1001
            bot = AsyncMock()
            bot.id = 777

            admin.is_admin = AsyncMock(return_value=False)
            admin.is_bot_admin = AsyncMock(return_value=True)
            admin.delete_message = AsyncMock(return_value=True)
            admin._send_group_notice = AsyncMock(return_value=True)
            admin._notify_spam_warning = AsyncMock(return_value=True)

            ban_mock = AsyncMock(return_value=True)

            async def _fake_ban(bot, chat_id, uid, reason="", banned_by=0):
                admin.banned_users.setdefault(chat_id, set()).add(uid)
                return True

            ban_mock.side_effect = _fake_ban
            admin.ban_user = ban_mock

            # 预先警告 2 次，第 3 次由 handle_bayes_spam 触发
            for _ in range(2):
                await admin.warn_user(bot, chat_id, user_id, "prior spam")

            message = _make_message(chat_id=chat_id, user_id=user_id)
            actor = ModerationActor(
                user_id=user_id,
                username="spammer",
                mention="@spammer",
                display_name="spammer",
            )

            with patch("config.performance.SPAM_BAN_THRESHOLD", 3), patch(
                "config.performance.SPAM_ESCALATE_ACTION", "ban"
            ), patch(
                "utils.moderation_actor.resolve_moderation_actor",
                AsyncMock(return_value=actor),
            ), patch(
                "services.group_admin.bayes_spam.spam_log.log_detection",
                AsyncMock(),
            ):
                handled = await admin.handle_bayes_spam(
                    bot, message, p_spam=0.95, source="auto"
                )

            assert handled is True
            ban_mock.assert_awaited_once()
            assert admin.is_user_banned_in_chat(chat_id, user_id)
