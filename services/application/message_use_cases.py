"""文本/图片消息应用用例。"""
from __future__ import annotations

import asyncio
import logging
import re
from typing import Any, Optional

from aiogram import Bot
from aiogram.types import Message

from config.performance import (
    AGENT_TOOLS_ENABLED,
    FOLLOW_UP_LLM_JUDGE,
    GROUP_MOD_TOOLS_ENABLED,
    HISTORY_COMPRESS_ENABLED,
    HISTORY_KEEP_RECENT,
    TYPING_KEEPALIVE_INTERVAL_SEC,
)
from config.text import pick_thinking_status
from models.database import get_or_create_user_data, save_user_data
from models.group_config import is_agent_web_tools_enabled, is_ai_mod_tools_enabled
from services.application.dto import (
    ChatSessionContext,
    IncomingChatContext,
    PhotoHandleResult,
    ReplyDeliveryMode,
    TextHandleResult,
)
from services.application.relevance_judge import judge_follow_up
from services.application.trigger_policy import evaluate_group_trigger
from services.gemini import download_and_encode_image, process_image_with_gemini
from services.group_context import build_group_system_addon
from services.llm import get_invoker
from services.llm.registry import resolve_vision_model_id
from services.llm.conversation import ConversationSnapshot
from services.llm.types import LLMChatRequest, LLMVisionRequest
from services.moderation_actions import apply_moderation_actions, parse_and_strip_mod_tags
from services.moderation_tools import should_use_group_tools_async
from services.agent_tools import (
    AgentToolContext,
    build_agent_system_addon,
    build_agent_tools,
)
from services.ports.moderation_mapping import build_tool_context_from_message
from utils.follow_up_tracker import (
    get_last_bot_reply_text,
    mark_bot_replied,
    mark_explicit_trigger,
    mark_follow_up_turn,
)
from utils.history_compress import compress_messages
from utils.reply_context import merge_prompt_with_reply_context
from utils.stream_reply import stream_to_telegram_message_or_fallback
from utils.telegram_text import ensure_telegram_text
from utils.typing_keepalive import typing_keepalive

DEFAULT_SYSTEM = (
    "你叫喵喵，群聊风格：直接、机灵、略毒舌，能吐槽，但别刻薄过头。"
    "只答当前问题，不延伸；先说结论，再补一句；"
    "全文尽量1到3句。默认简体中文，不复述，不反问，不说废话，不要客服腔。"
    "评价类必须明确站队；不确定就直说，别瞎编。"
)

MODERATION_INTENT_KEYWORDS = (
    "封禁",
    "ban",
    "踢",
    "kick",
    "禁言",
    "mute",
    "警告",
    "warn",
    "删除",
    "删掉",
    "del",
    "解封",
    "unban",
    "解除禁言",
    "unmute",
)
TARGET_UID_PATTERN = re.compile(r"(?:user[_\s-]?id[:：]?\s*)?(\d{5,})")


def _has_moderation_intent(text: str) -> bool:
    msg = (text or "").strip().lower()
    if not msg:
        return False
    return any(k in msg for k in MODERATION_INTENT_KEYWORDS)


def _extract_target_user_id(text: str) -> Optional[int]:
    m = TARGET_UID_PATTERN.search(text or "")
    if not m:
        return None
    try:
        return int(m.group(1))
    except (TypeError, ValueError):
        return None


class HandleTextMessageUseCase:
    async def execute(
        self,
        *,
        bot: Bot,
        message: Message,
        incoming: IncomingChatContext,
        user_data: Any,
        group_data: Optional[Any],
        status_message_holder: dict,
    ) -> TextHandleResult:
        """
        status_message_holder: 可变 dict，键 'msg' 由 handler 写入占位 Message（供 presenter 编辑）。
        """
        chat_type = incoming.chat_type
        user_id = incoming.user_id
        chat_id = incoming.chat_id

        if not evaluate_group_trigger(incoming):
            return TextHandleResult(handled=False)

        if chat_type in ("group", "supergroup"):
            if incoming.is_reply_to_bot or incoming.is_mention or incoming.has_wake_word:
                mark_explicit_trigger(chat_id, user_id)
            else:
                mark_follow_up_turn(chat_id, user_id)
                # 续聊「收紧器」：默认关闭；仅在开启时用小模型确认相关性。
                if FOLLOW_UP_LLM_JUDGE and incoming.message_text:
                    last_reply = get_last_bot_reply_text(chat_id, user_id)
                    if last_reply and not await judge_follow_up(
                        incoming.message_text, last_reply
                    ):
                        return TextHandleResult(handled=False)

        if chat_type in ("group", "supergroup") and group_data is not None:
            model_source = group_data
        else:
            model_source = user_data
        session = ChatSessionContext.from_user_data(
            model_source, storage_user_id=user_id, storage_chat_id=chat_id
        )
        user_session = ChatSessionContext.from_user_data(
            user_data, storage_user_id=user_id, storage_chat_id=chat_id
        )

        promt = incoming.message_text
        if message.voice:
            from services.voice import process_voice_message

            promt = await process_voice_message(bot, message, user_id)
        promt = merge_prompt_with_reply_context(promt, message.reply_to_message)

        invoker = get_invoker()
        model_spec = invoker.resolve(session.model_id)
        if not model_spec:
            return TextHandleResult(
                early_reply=f"当前模型未在配置中注册（{session.model_id}）。请在菜单中重新选择模型。",
                persist_user_id=user_id,
                persist_chat_id=chat_id,
            )

        moderation_intent = _has_moderation_intent(promt)
        hinted_target_user_id = _extract_target_user_id(promt)
        group_mod_policy_enabled = False
        use_group_mod_tools = False
        use_mod_tag_fallback = False
        if chat_type in ("group", "supergroup"):
            group_mod_policy_enabled = GROUP_MOD_TOOLS_ENABLED and await is_ai_mod_tools_enabled(
                chat_id
            )
            use_group_mod_tools = await should_use_group_tools_async(
                chat_type, model_spec, chat_id
            )
            use_mod_tag_fallback = group_mod_policy_enabled and not model_spec.supports("tools")
        use_agent_tools = (
            AGENT_TOOLS_ENABLED
            and model_spec.supports("tools")
            and (
                chat_type == "private"
                or chat_type in ("group", "supergroup")
            )
        )
        web_tools_enabled = False
        if use_agent_tools:
            web_tools_enabled = await is_agent_web_tools_enabled(
                chat_id, chat_type=chat_type
            )
        use_tools = use_group_mod_tools or use_agent_tools
        system_instruction = session.system_message or DEFAULT_SYSTEM
        conversation = ConversationSnapshot.from_session(user_session)
        if HISTORY_COMPRESS_ENABLED and conversation.messages:
            compressed = compress_messages(
                conversation.messages,
                keep_recent=HISTORY_KEEP_RECENT,
            )
            conversation = ConversationSnapshot(
                messages=compressed,
                voice_answer=conversation.voice_answer,
                voice_type=conversation.voice_type,
            )

        llm_request = LLMChatRequest(
            model_id=session.model_id,
            conversation=conversation,
            prompt=promt,
            system_instruction=system_instruction,
        )

        if chat_type in ("group", "supergroup"):
            try:
                group_addon = await build_group_system_addon(
                    bot,
                    message,
                    use_tools=use_group_mod_tools,
                    enable_mod_tags=use_mod_tag_fallback,
                )
            except Exception as e:
                logging.exception("构建群聊上下文失败，将跳过群管附加说明: %s", e)
                group_addon = ""
            if group_addon:
                llm_request.system_instruction = f"{system_instruction}\n\n{group_addon}"
            if use_agent_tools:
                mod_ctx = await build_tool_context_from_message(message)
                agent_ctx = AgentToolContext(
                    chat_id=chat_id,
                    operator_user_id=user_id,
                    bot=bot,
                    chat_type=chat_type,
                    moderation_ctx=mod_ctx if use_group_mod_tools else None,
                )
                agent_addon = build_agent_system_addon(
                    agent_ctx,
                    include_moderation=use_group_mod_tools,
                    include_web_tools=web_tools_enabled,
                )
                if agent_addon:
                    llm_request.system_instruction = (
                        f"{llm_request.system_instruction}\n\n{agent_addon}"
                    )

        if not invoker.is_available(session.model_id):
            return TextHandleResult(
                early_reply=invoker.unavailable_reason(session.model_id),
                persist_user_id=user_id,
                persist_chat_id=chat_id,
            )

        prefer_voice_out = incoming.has_voice and user_session.voice_answer
        delivery_mode = ReplyDeliveryMode.NONE
        response_message = ""

        try:
            async with typing_keepalive(
                bot,
                chat_id,
                interval_sec=TYPING_KEEPALIVE_INTERVAL_SEC,
            ):
                if use_tools:
                    status_message_holder["msg"] = await message.reply(pick_thinking_status())
                    tools = build_agent_tools(
                        include_moderation=use_group_mod_tools,
                        include_history=chat_type in ("group", "supergroup"),
                        include_web_tools=web_tools_enabled,
                    )
                    mod_ctx = await build_tool_context_from_message(message)
                    agent_ctx = AgentToolContext(
                        chat_id=chat_id,
                        operator_user_id=user_id,
                        bot=bot,
                        chat_type=chat_type,
                        moderation_ctx=mod_ctx if use_group_mod_tools else None,
                    )
                    tool_choice: Any = "auto"
                    has_target = bool(mod_ctx.reply_target_user_id or hinted_target_user_id)
                    if (
                        use_group_mod_tools
                        and moderation_intent
                        and mod_ctx.requester_is_admin
                        and has_target
                    ):
                        tool_choice = {
                            "type": "function",
                            "function": {"name": "telegram_moderate"},
                        }
                    if (
                        use_group_mod_tools
                        and moderation_intent
                        and hinted_target_user_id
                        and not mod_ctx.reply_target_user_id
                    ):
                        llm_request.system_instruction = (
                            f"{llm_request.system_instruction}\n"
                            f"补充目标提示：本轮可直接使用 target_user_id={hinted_target_user_id}。"
                        )
                    response_message = await invoker.chat_with_agent_tools(
                        llm_request,
                        agent_ctx,
                        tools,
                        tool_choice=tool_choice,
                    )
                    delivery_mode = ReplyDeliveryMode.PLACEHOLDER_THEN_EDIT
                elif model_spec.supports("stream") and not prefer_voice_out:
                    stream = invoker.iter_chat(llm_request)
                    response_message = await stream_to_telegram_message_or_fallback(
                        message, stream
                    )
                    delivery_mode = ReplyDeliveryMode.STREAM_ALREADY_SENT
                else:
                    status_message_holder["msg"] = await message.reply(pick_thinking_status())
                    response_message = await invoker.chat(llm_request)
                    delivery_mode = ReplyDeliveryMode.PLACEHOLDER_THEN_EDIT

            mod_note_reply = None
            if use_mod_tag_fallback:
                response_message, mod_actions = parse_and_strip_mod_tags(
                    response_message or ""
                )
                if chat_type in ("group", "supergroup") and mod_actions:
                    from services.group_admin import group_admin

                    requester_is_admin = await group_admin.is_admin(
                        bot, chat_id, user_id
                    )
                    mod_notes = await apply_moderation_actions(
                        bot,
                        message,
                        mod_actions,
                        requester_is_admin=requester_is_admin,
                    )
                    if mod_notes:
                        note = "；".join(mod_notes)
                        if delivery_mode == ReplyDeliveryMode.STREAM_ALREADY_SENT:
                            mod_note_reply = note
                        elif response_message:
                            response_message = f"{response_message}\n（{note}）"
                        else:
                            response_message = note

            response_message = ensure_telegram_text(response_message or "")
            user_session.messages.append({"role": "user", "content": promt})
            user_session.messages.append(
                {"role": "assistant", "content": response_message}
            )
            user_session.count_messages += 1
            user_session.apply_to_user_data(user_data)
            asyncio.create_task(save_user_data(user_id, chat_id))

            if chat_type in ("group", "supergroup") and response_message.strip():
                mark_bot_replied(chat_id, user_id, text=response_message)

            return TextHandleResult(
                response_text=response_message,
                delivery_mode=delivery_mode,
                prefer_voice_out=prefer_voice_out,
                mod_note_reply=mod_note_reply,
                persist_user_id=user_id,
                persist_chat_id=chat_id,
            )
        except Exception as e:
            logging.exception(e)
            err = str(e)
            if model_spec.provider == "openrouter":
                if "429" in err:
                    err = (
                        f"{err}\n\n"
                        "提示：当前 OpenRouter 免费模型可能被上游限流，可换其它 🆓 模型，"
                        "或在 .env 设置 OPENROUTER_PROVIDER_SORT=throughput。"
                    )
                elif "502" in err or "503" in err or "504" in err:
                    err = (
                        f"{err}\n\n"
                        "提示：OpenRouter 上游节点暂时不可用，请换模型或稍后再试。"
                    )
            return TextHandleResult(
                error_message=err,
                delivery_mode=delivery_mode,
                persist_user_id=user_id,
                persist_chat_id=chat_id,
            )


class HandlePhotoMessageUseCase:
    async def execute(
        self,
        *,
        bot: Bot,
        message: Message,
        user_data: Any,
    ) -> PhotoHandleResult:
        user_id = message.from_user.id
        chat_id = message.chat.id

        text = message.caption or "请用中文简要描述这张图片的内容。"
        photo = message.photo[-1]
        file_info = await message.bot.get_file(photo.file_id)
        file_url = f"https://api.telegram.org/file/bot{bot.token}/{file_info.file_path}"
        base64_image = await download_and_encode_image(file_url)

        invoker = get_invoker()
        chat_model_id = user_data.model
        vision_model_id = resolve_vision_model_id(
            chat_model_id, purpose="describe"
        )
        if not vision_model_id:
            return PhotoHandleResult(
                early_reply=(
                    "当前没有可用的识图模型。请在 .env 配置 GEMINI_API_KEY 或 "
                    "OPENROUTER_API_KEY，或在菜单选择带「视觉」的 OpenRouter 模型。"
                ),
                persist_user_id=user_id,
                persist_chat_id=chat_id,
            )

        vision_request = LLMVisionRequest(
            model_id=vision_model_id,
            prompt=text,
            image_base64=base64_image,
        )
        try:
            ai_response = await invoker.vision(vision_request)
        except Exception as first_err:
            err_text = str(first_err).lower()
            if vision_model_id == chat_model_id and (
                "multimodal" in err_text or "not a multimodal" in err_text
            ):
                fallback_id = resolve_vision_model_id("", purpose="describe")
                if fallback_id and fallback_id != vision_model_id:
                    vision_request.model_id = fallback_id
                    ai_response = await invoker.vision(vision_request)
                else:
                    ai_response = await process_image_with_gemini(text, base64_image)
            else:
                raise first_err

        user_data.count_messages += 1
        await save_user_data(user_id, chat_id)

        return PhotoHandleResult(
            response_text=ai_response,
            persist_user_id=user_id,
            persist_chat_id=chat_id,
        )
