"""小模型相关性判断（续聊「收紧器」）。

仅在 FOLLOW_UP_LLM_JUDGE 开启时使用：在规则判定可续聊后，再用一个小模型
确认本条消息是否真的在延续刚才的对话。fail-open：任何异常/超时都返回 True，
不阻断正常回复。
"""
from __future__ import annotations

import asyncio
import logging

from config.performance import SMALL_MODEL_ID, SMALL_MODEL_TIMEOUT_SEC
from services.llm import get_invoker
from services.llm.conversation import ConversationSnapshot
from services.llm.types import LLMChatRequest

_JUDGE_SYSTEM = "你是相关性判断器，只输出 是 或 否。"


async def judge_follow_up(prompt: str, last_bot_reply: str) -> bool:
    """判断本条消息是否在延续刚才的对话。

    返回 True 表示相关（可继续回复），False 表示不相关（应跳过）。
    fail-open：超时或任何异常一律返回 True。
    """
    try:
        invoker = get_invoker()
        model_id = SMALL_MODEL_ID or invoker.registry.default_model_id
        if not model_id:
            return True

        question = (
            f"刚才机器人说：{(last_bot_reply or '').strip()[:500]}\n"
            f"用户现在说：{(prompt or '').strip()[:500]}\n"
            "这是在延续刚才对话吗?只答 是/否"
        )
        request = LLMChatRequest(
            model_id=model_id,
            prompt=question,
            system_instruction=_JUDGE_SYSTEM,
            conversation=ConversationSnapshot(messages=[]),
        )
        text = await asyncio.wait_for(
            invoker.chat(request), timeout=SMALL_MODEL_TIMEOUT_SEC
        )
        ans = (text or "").strip()
        # 明确出现「否 / 不」才判为不相关；其余（含空回复）保守认为相关
        if ans.startswith("否") or ans.startswith("不"):
            return False
        return True
    except Exception as e:  # fail-open（含 asyncio.TimeoutError）
        logging.debug("relevance judge fail-open: %s", e)
        return True
