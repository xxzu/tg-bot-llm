"""
统一 LLM 调用入口。业务层只依赖本模块，不直接引用 nvidia/openrouter/gemini 服务。
"""
from __future__ import annotations

import asyncio
from typing import Any, AsyncIterator, Optional

from config.performance import (
    CHAT_TIMEOUT_SEC,
    CHAT_TOOLS_TIMEOUT_SEC,
    STREAM_FIRST_TOKEN_TIMEOUT_SEC,
)
from services.llm.adapters import gemini_adapter, openai_compat
from services.llm.registry import LLMRegistry, ModelSpec, get_registry
from services.llm.types import LLMChatRequest, LLMVisionRequest
from services.agent_tools import AgentToolContext, execute_agent_tool
from services.ports.moderation_context import ModerationToolContext

# 超时统一的可读错误（由 message_use_cases 的 except 分支透传给用户）
LLM_TIMEOUT_MESSAGE = "模型响应超时，请重试或换模型"


class LLMInvoker:
    def __init__(self, registry: Optional[LLMRegistry] = None) -> None:
        self._registry = registry or get_registry()

    @property
    def registry(self) -> LLMRegistry:
        return self._registry

    def resolve(self, model_id: str) -> Optional[ModelSpec]:
        return self._registry.get_model(model_id)

    def is_available(self, model_id: str) -> bool:
        return self._registry.is_model_available(model_id)

    def unavailable_reason(self, model_id: str) -> str:
        spec = self.resolve(model_id)
        if not spec:
            return f"模型未在配置中注册: {model_id}"
        prov = self._registry.providers.get(spec.provider)
        if not prov:
            return f"未知提供商: {spec.provider}"
        if not prov.is_available():
            return f"{prov.label} API 未配置（环境变量 {prov.api_key_env}）"
        return ""

    async def chat(self, request: LLMChatRequest) -> str:
        spec = self._require_model(request.model_id)
        prov = self._require_provider(spec)
        self._require_available(spec, prov)

        if prov.kind == "gemini":
            coro = gemini_adapter.complete(request)
        else:
            coro = openai_compat.complete(self._registry, prov, spec, request)
        try:
            return await asyncio.wait_for(coro, timeout=CHAT_TIMEOUT_SEC)
        except asyncio.TimeoutError as e:
            raise TimeoutError(LLM_TIMEOUT_MESSAGE) from e

    async def iter_chat(self, request: LLMChatRequest) -> AsyncIterator[str]:
        spec = self._require_model(request.model_id)
        prov = self._require_provider(spec)
        self._require_available(spec, prov)

        if prov.kind == "gemini":
            source = gemini_adapter.iter_complete(request)
        else:
            source = openai_compat.iter_complete(self._registry, prov, spec, request)

        # 仅对「等待首个 token」施加超时；首包到达后不再限制整体时长，避免长答案被截断
        iterator = source.__aiter__()
        try:
            first = await asyncio.wait_for(
                iterator.__anext__(), timeout=STREAM_FIRST_TOKEN_TIMEOUT_SEC
            )
        except asyncio.TimeoutError as e:
            raise TimeoutError(LLM_TIMEOUT_MESSAGE) from e
        except StopAsyncIteration:
            return
        yield first
        async for piece in iterator:
            yield piece

    async def chat_with_tools(
        self,
        request: LLMChatRequest,
        tool_ctx: ModerationToolContext,
    ) -> str:
        spec = self._require_model(request.model_id)
        if not spec.supports("tools"):
            raise ValueError(f"模型 {spec.id} 不支持 function calling")
        prov = self._require_provider(spec)
        self._require_available(spec, prov)
        if prov.kind == "gemini":
            raise ValueError("Gemini 暂不支持群管 tools")
        try:
            return await asyncio.wait_for(
                openai_compat.complete_with_tools(
                    self._registry, prov, spec, request, tool_ctx
                ),
                timeout=CHAT_TOOLS_TIMEOUT_SEC,
            )
        except asyncio.TimeoutError as e:
            raise TimeoutError(LLM_TIMEOUT_MESSAGE) from e

    async def chat_with_agent_tools(
        self,
        request: LLMChatRequest,
        agent_ctx: AgentToolContext,
        tools: list,
        *,
        tool_choice: Any = "auto",
    ) -> str:
        spec = self._require_model(request.model_id)
        if not spec.supports("tools"):
            raise ValueError(f"模型 {spec.id} 不支持 function calling")
        prov = self._require_provider(spec)
        self._require_available(spec, prov)
        if prov.kind == "gemini":
            raise ValueError("Gemini 暂不支持 agent tools")

        async def _exec(name, args, _ctx):
            return await execute_agent_tool(name, args, agent_ctx)

        mod_ctx = agent_ctx.moderation_ctx or ModerationToolContext(
            chat_id=agent_ctx.chat_id,
            operator_user_id=agent_ctx.operator_user_id,
            requester_is_admin=False,
        )
        try:
            return await asyncio.wait_for(
                openai_compat.complete_with_tools(
                    self._registry,
                    prov,
                    spec,
                    request,
                    mod_ctx,
                    tools=tools,
                    tool_executor=_exec,
                    tool_choice=tool_choice,
                ),
                timeout=CHAT_TOOLS_TIMEOUT_SEC,
            )
        except asyncio.TimeoutError as e:
            raise TimeoutError(LLM_TIMEOUT_MESSAGE) from e

    async def vision(self, request: LLMVisionRequest) -> str:
        spec = self._require_model(request.model_id)
        if not spec.supports("vision"):
            raise ValueError(f"模型 {spec.id} 不支持视觉")
        prov = self._require_provider(spec)
        self._require_available(spec, prov)

        if prov.kind == "gemini":
            from services.gemini import process_image_with_gemini

            return await process_image_with_gemini(request.prompt, request.image_base64)

        return await openai_compat.vision(self._registry, prov, spec, request)

    def _require_model(self, model_id: str) -> ModelSpec:
        spec = self.resolve(model_id)
        if not spec:
            raise ValueError(self.unavailable_reason(model_id))
        return spec

    def _require_provider(self, spec: ModelSpec):
        prov = self._registry.providers.get(spec.provider)
        if not prov:
            raise ValueError(f"未知提供商: {spec.provider}")
        return prov

    def _require_available(self, spec: ModelSpec, prov) -> None:
        if not prov.is_available():
            raise ValueError(f"{prov.label} API 未配置（{prov.api_key_env}）")


_invoker: Optional[LLMInvoker] = None


def get_invoker() -> LLMInvoker:
    global _invoker
    if _invoker is None:
        _invoker = LLMInvoker()
    return _invoker
