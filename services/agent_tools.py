"""
General agent tools: websearch, webfetch, group history search, ask_user.
Works alongside moderation_tools for function calling.
"""
from __future__ import annotations

import asyncio
import json
import logging
import uuid
from dataclasses import dataclass, field
from typing import Any, Dict, List, Optional

from aiogram import Bot
from aiogram.types import InlineKeyboardButton, InlineKeyboardMarkup

from config.performance import (
    ASK_USER_TIMEOUT_SEC,
    WEBFETCH_ENABLED,
    WEBSEARCH_ENABLED,
    WEBSEARCH_MAX_RESULTS,
)
from middleware.message_cache import search_messages
from services.moderation_tools import (
    OPENAI_MODERATION_TOOLS,
    ModerationToolContext,
    build_tools_system_addon,
    execute_tool as execute_moderation_tool,
)
from services.web_fetch import fetch_url

logger = logging.getLogger(__name__)

_WEBSEARCH_TOOL = {
    "type": "function",
    "function": {
        "name": "websearch",
        "description": "使用 DuckDuckGo 搜索网络信息，适合查新闻、事实、最新资料。返回标题、摘要与链接。",
        "parameters": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "搜索关键词"},
                "max_results": {
                    "type": "integer",
                    "description": "最多返回条数，默认 5",
                },
            },
            "required": ["query"],
        },
    },
}

_WEBFETCH_TOOL = {
    "type": "function",
    "function": {
        "name": "webfetch",
        "description": (
            "抓取指定 URL 的网页正文（Markdown）。"
            "适合在 websearch 找到链接后阅读全文；不要无必要地抓取 t.me 链接。"
        ),
        "parameters": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "要抓取的 http(s) URL"},
            },
            "required": ["url"],
        },
    },
}

AGENT_GENERAL_TOOLS: List[dict] = [
    _WEBSEARCH_TOOL,
    _WEBFETCH_TOOL,
    {
        "type": "function",
        "function": {
            "name": "search_group_history",
            "description": "在本群最近缓存的消息中搜索关键词，用于回顾群聊讨论。",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "搜索关键词"},
                    "limit": {"type": "integer", "description": "最多返回条数"},
                },
                "required": ["query"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "ask_user",
            "description": (
                "向当前用户提问并等待其点击按钮回答。"
                "options 为 2～4 个简短选项。"
            ),
            "parameters": {
                "type": "object",
                "properties": {
                    "question": {"type": "string", "description": "要问用户的问题"},
                    "options": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "2～4 个选项",
                    },
                },
                "required": ["question", "options"],
            },
        },
    },
]


@dataclass
class AgentToolContext:
    chat_id: int
    operator_user_id: int
    bot: Bot
    chat_type: str = "private"
    moderation_ctx: Optional[ModerationToolContext] = None


@dataclass
class _PendingAsk:
    event: asyncio.Event = field(default_factory=asyncio.Event)
    answer: str = ""


_pending_asks: Dict[str, _PendingAsk] = {}


def _web_tool_names() -> List[str]:
    names: List[str] = []
    if WEBSEARCH_ENABLED:
        names.append("websearch")
    if WEBFETCH_ENABLED:
        names.append("webfetch")
    return names


def build_agent_tools(
    *,
    include_moderation: bool,
    include_history: bool,
    include_web_tools: bool = True,
) -> List[dict]:
    tools: List[dict] = []
    if include_moderation:
        tools.extend(OPENAI_MODERATION_TOOLS)
    if include_web_tools:
        allowed = set(_web_tool_names())
        tools.extend(
            t for t in AGENT_GENERAL_TOOLS
            if t["function"]["name"] in allowed
            or t["function"]["name"] not in ("websearch", "webfetch")
        )
    else:
        tools.extend(
            t
            for t in AGENT_GENERAL_TOOLS
            if t["function"]["name"] not in ("websearch", "webfetch")
        )
    if not include_history:
        tools = [t for t in tools if t["function"]["name"] != "search_group_history"]
    return tools


def build_agent_tools_schema(
    *,
    chat_type: str = "private",
    include_moderation: bool = False,
    include_web_tools: bool = True,
    include_history: bool | None = None,
) -> List[dict]:
    """OpenAI tools schema for diagnostics / tests."""
    if include_history is None:
        include_history = chat_type in ("group", "supergroup")
    return build_agent_tools(
        include_moderation=include_moderation,
        include_history=include_history,
        include_web_tools=include_web_tools,
    )


def build_agent_system_addon(
    ctx: AgentToolContext,
    *,
    include_moderation: bool,
    include_web_tools: bool = True,
) -> str:
    parts: List[str] = []
    if include_moderation and ctx.moderation_ctx:
        parts.append(build_tools_system_addon(ctx.moderation_ctx))
    tool_names: List[str] = []
    if include_moderation:
        tool_names.extend(
            ["check_message_violation", "telegram_moderate", "get_group_moderation_status"]
        )
    if include_web_tools:
        tool_names.extend(_web_tool_names())
    if ctx.chat_type in ("group", "supergroup"):
        tool_names.append("search_group_history")
    tool_names.append("ask_user")
    hints = []
    if include_web_tools and WEBSEARCH_ENABLED:
        hints.append("需要实时信息时用 websearch 找链接")
    if include_web_tools and WEBFETCH_ENABLED:
        hints.append("需要读全文时用 webfetch 抓取网页（先 search 再 fetch）")
    if ctx.chat_type in ("group", "supergroup"):
        hints.append("回顾群聊用 search_group_history（结果含 user_id，可用于 telegram_moderate.target_user_id）")
    hints.append("需要用户选择时用 ask_user")
    if include_web_tools and WEBFETCH_ENABLED:
        hints.append("不要无必要地抓取 t.me 链接")
    parts.append(
        "【通用工具】可用 function calling：" + "、".join(tool_names) + "。"
        + "；".join(hints) + "。"
    )
    return "\n\n".join(p for p in parts if p)


async def _websearch(query: str, max_results: int) -> str:
    q = (query or "").strip()
    if not q:
        return json.dumps({"ok": False, "message": "query 为空"}, ensure_ascii=False)
    limit = min(max(1, max_results or WEBSEARCH_MAX_RESULTS), 10)
    try:
        from duckduckgo_search import DDGS

        results = []
        with DDGS() as ddgs:
            for item in ddgs.text(q, max_results=limit):
                results.append(
                    {
                        "title": item.get("title", ""),
                        "body": (item.get("body") or "")[:300],
                        "href": item.get("href", ""),
                    }
                )
        return json.dumps({"ok": True, "results": results}, ensure_ascii=False)
    except ImportError:
        logger.warning(
            "websearch: duckduckgo_search unavailable, falling back to Instant Answer API"
        )
        import httpx

        url = "https://api.duckduckgo.com/"
        params = {"q": q, "format": "json", "no_redirect": 1}
        async with httpx.AsyncClient(timeout=15.0) as client:
            resp = await client.get(url, params=params)
            resp.raise_for_status()
            data = resp.json()
        related = data.get("RelatedTopics") or []
        out = []
        for topic in related[:limit]:
            if isinstance(topic, dict) and "Text" in topic:
                out.append({"title": topic.get("Text", ""), "href": topic.get("FirstURL", "")})
        return json.dumps({"ok": True, "results": out, "fallback": True}, ensure_ascii=False)
    except Exception as e:
        logger.exception("websearch failed")
        return json.dumps({"ok": False, "message": str(e)}, ensure_ascii=False)


async def _webfetch(url: str) -> str:
    result = await fetch_url(url)
    ok = not result.get("error") and bool(result.get("content"))
    payload = {"ok": ok, **result}
    if result.get("error") and result.get("content"):
        payload["ok"] = True
        payload["warning"] = result["error"]
        payload.pop("error", None)
    return json.dumps(payload, ensure_ascii=False)


async def _search_group_history(chat_id: int, query: str, limit: int) -> str:
    rows = await search_messages(chat_id, query, limit=min(max(limit or 10, 1), 30))
    return json.dumps({"ok": True, "matches": rows}, ensure_ascii=False)


async def _ask_user(ctx: AgentToolContext, question: str, options: List[str]) -> str:
    opts = [str(o).strip() for o in (options or []) if str(o).strip()]
    if len(opts) < 2:
        return json.dumps({"ok": False, "message": "至少需要 2 个选项"}, ensure_ascii=False)
    opts = opts[:4]
    req_id = uuid.uuid4().hex[:12]
    pending = _PendingAsk()
    _pending_asks[req_id] = pending

    buttons = [
        [InlineKeyboardButton(text=o[:64], callback_data=f"ask:{req_id}:{i}")]
        for i, o in enumerate(opts)
    ]
    kb = InlineKeyboardMarkup(inline_keyboard=buttons)
    try:
        await ctx.bot.send_message(
            ctx.chat_id,
            f"❓ {question}",
            reply_markup=kb,
        )
    except Exception as e:
        _pending_asks.pop(req_id, None)
        return json.dumps({"ok": False, "message": str(e)}, ensure_ascii=False)

    try:
        await asyncio.wait_for(pending.event.wait(), timeout=ASK_USER_TIMEOUT_SEC)
        return json.dumps({"ok": True, "answer": pending.answer}, ensure_ascii=False)
    except asyncio.TimeoutError:
        return json.dumps({"ok": False, "message": "用户未在时限内回答"}, ensure_ascii=False)
    finally:
        _pending_asks.pop(req_id, None)


def resolve_ask_user_callback(req_id: str, option_index: int, options_count: int) -> Optional[str]:
    pending = _pending_asks.get(req_id)
    if not pending or pending.event.is_set():
        return None
    pending.answer = f"选项 {option_index + 1}"
    pending.event.set()
    return pending.answer


async def execute_agent_tool(
    name: str,
    arguments: Any,
    ctx: AgentToolContext,
) -> str:
    if isinstance(arguments, str):
        try:
            arguments = json.loads(arguments) if arguments.strip() else {}
        except json.JSONDecodeError:
            arguments = {}
    if not isinstance(arguments, dict):
        arguments = {}

    mod_names = {t["function"]["name"] for t in OPENAI_MODERATION_TOOLS}
    if name in mod_names:
        if not ctx.moderation_ctx:
            return json.dumps({"ok": False, "message": "群管工具不可用"}, ensure_ascii=False)
        return await execute_moderation_tool(name, arguments, ctx.moderation_ctx)

    if name == "websearch":
        if not WEBSEARCH_ENABLED:
            return json.dumps({"ok": False, "message": "websearch 已禁用"}, ensure_ascii=False)
        return await _websearch(
            str(arguments.get("query") or ""),
            int(arguments.get("max_results") or WEBSEARCH_MAX_RESULTS),
        )
    if name == "webfetch":
        if not WEBFETCH_ENABLED:
            return json.dumps({"ok": False, "message": "webfetch 已禁用"}, ensure_ascii=False)
        return await _webfetch(str(arguments.get("url") or ""))
    if name == "search_group_history":
        return await _search_group_history(
            ctx.chat_id,
            str(arguments.get("query") or ""),
            int(arguments.get("limit") or 10),
        )
    if name == "ask_user":
        return await _ask_user(
            ctx,
            str(arguments.get("question") or ""),
            arguments.get("options") or [],
        )
    return json.dumps({"ok": False, "message": f"未知工具: {name}"}, ensure_ascii=False)
