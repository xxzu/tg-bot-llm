"""Auto-delete Telegram service messages when enabled per group."""
from __future__ import annotations

import logging

from aiogram import F, Router
from aiogram.types import Message

from config.settings import bot
from models.group_config import is_delete_service_messages_enabled

router = Router()
logger = logging.getLogger(__name__)

_SERVICE_FILTER = (
    F.new_chat_members
    | F.left_chat_member
    | F.pinned_message
    | F.forum_topic_created
    | F.forum_topic_closed
    | F.forum_topic_reopened
    | F.general_forum_topic_hidden
    | F.general_forum_topic_unhidden
    | F.video_chat_started
    | F.video_chat_ended
    | F.video_chat_participants_invited
)


@router.message(_SERVICE_FILTER)
async def delete_service_message(message: Message):
    if message.chat.type not in ("group", "supergroup"):
        return
    if not await is_delete_service_messages_enabled(message.chat.id):
        return
    try:
        await bot.delete_message(message.chat.id, message.message_id)
    except Exception as e:
        logger.debug("delete service message failed: %s", e)
