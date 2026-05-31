"""群聊 Follow-up 续聊：记录 bot 最近一次回复时间与用户续聊轮次。"""
from __future__ import annotations

import time
from collections import defaultdict
from typing import Tuple

Key = Tuple[int, int]  # (chat_id, user_id)

_last_bot_reply: dict[Key, float] = defaultdict(float)
_user_turns_since_reply: dict[Key, int] = defaultdict(int)
# bot 最近一次回复的正文（供小模型续聊相关性判断使用）
_last_bot_reply_text: dict[Key, str] = {}


def mark_bot_replied(chat_id: int, user_id: int, text: str = "") -> None:
    """Bot 成功回复后刷新时间戳（不重置续聊轮次）。

    text: 可选，记录最近一次回复正文，供 FOLLOW_UP_LLM_JUDGE 判断相关性。
    """
    key = (chat_id, user_id)
    _last_bot_reply[key] = time.monotonic()
    if text:
        _last_bot_reply_text[key] = text


def get_last_bot_reply_text(chat_id: int, user_id: int) -> str:
    """读取 bot 最近一次回复正文（无记录返回空串）。"""
    return _last_bot_reply_text.get((chat_id, user_id), "")


def mark_explicit_trigger(chat_id: int, user_id: int) -> None:
    """@ / 回复 bot / 唤醒词：重置续聊轮次并刷新时间。"""
    key = (chat_id, user_id)
    _last_bot_reply[key] = time.monotonic()
    _user_turns_since_reply[key] = 0


def mark_follow_up_turn(chat_id: int, user_id: int) -> None:
    """用户通过续聊（免 @）发送的消息计入轮次。"""
    key = (chat_id, user_id)
    if key in _last_bot_reply:
        _user_turns_since_reply[key] += 1


def is_follow_up_eligible(
    chat_id: int,
    user_id: int,
    *,
    window_sec: float,
    max_user_turns: int,
) -> bool:
    key = (chat_id, user_id)
    last = _last_bot_reply.get(key)
    if not last:
        return False
    if time.monotonic() - last > window_sec:
        return False
    return _user_turns_since_reply.get(key, 0) < max_user_turns
