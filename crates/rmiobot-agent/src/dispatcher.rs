use async_trait::async_trait;
use rmiobot_config::{AgentConfig, PerformanceConfig};
use rmiobot_core::{DispatchResult, IncomingChatContext, ReplyDeliveryMode};
use rmiobot_pipeline::{match_simple_reply, LlmInvoker};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::client::{LlmChatRequest, LlmError, OpenAiClient, RoutedLlmError};
use crate::cue::{render_cue_section, CueHint, CueProvider, MAX_INJECTED_CUES};
use crate::history::HistoryProvider;
use crate::memory::PersonalMemoryProvider;
use crate::model_selection::ModelSelector;
use crate::output_guard::{
    apply_history_char_budget, limit_short_term_memory, validate_model_output,
    validate_model_output_prefix,
};
use crate::prompt::{PromptBundle, PromptInput, PromptLimits};
use crate::provider_router::{ModelTarget, ProviderFailure};
use crate::tool_loop::{
    run_tool_loop, run_tool_loop_stream, HistoryTurn, ToolLoopError, ToolLoopRequest,
    ToolStreamTimeouts,
};
use crate::tools::{
    build_executor_with_context, build_tool_specs_with_runtime, ModerationRuntime, StickerRuntime,
    ToolExecutionContext,
};

const STREAM_INTERRUPTED_NOTICE: &str = "\n\n⚠️ 流式输出已中断，请重试或切换模型。";

fn live_stream_relay(
    destination: Option<mpsc::Sender<String>>,
    max_chars: usize,
) -> (
    mpsc::Sender<String>,
    tokio::task::JoinHandle<Option<String>>,
) {
    let (provider_tx, mut provider_rx) = mpsc::channel::<String>(64);
    let relay = tokio::spawn(async move {
        let mut visible = String::new();
        let mut guard_error = None;
        while let Some(token) = provider_rx.recv().await {
            if guard_error.is_some() {
                continue;
            }
            visible.push_str(&token);
            if let Err(reason) = validate_model_output_prefix(&visible, max_chars) {
                guard_error = Some(reason);
                if let Some(tx) = destination.as_ref() {
                    let _ = tx.send(STREAM_INTERRUPTED_NOTICE.into()).await;
                }
                continue;
            }
            if let Some(tx) = destination.as_ref() {
                let _ = tx.send(token).await;
            }
        }
        guard_error
    });
    (provider_tx, relay)
}

async fn notify_stream_interrupted(destination: &Option<mpsc::Sender<String>>) {
    if let Some(tx) = destination {
        let _ = tx.send(STREAM_INTERRUPTED_NOTICE.into()).await;
    }
}

pub struct DefaultLlmInvoker {
    client: OpenAiClient,
    agent: AgentConfig,
    perf: PerformanceConfig,
    history: Option<Arc<dyn HistoryProvider>>,
    personal_memory: Option<Arc<dyn PersonalMemoryProvider>>,
    models: Option<Arc<dyn ModelSelector>>,
    moderation: Option<Arc<dyn ModerationRuntime>>,
    stickers: Option<Arc<dyn StickerRuntime>>,
    cues: Option<Arc<dyn CueProvider>>,
}

impl DefaultLlmInvoker {
    pub fn new(client: OpenAiClient, agent: AgentConfig, perf: PerformanceConfig) -> Self {
        Self {
            client,
            agent,
            perf,
            history: None,
            personal_memory: None,
            models: None,
            moderation: None,
            stickers: None,
            cues: None,
        }
    }

    pub fn with_history(mut self, provider: Arc<dyn HistoryProvider>) -> Self {
        self.history = Some(provider);
        self
    }

    pub fn with_personal_memory(mut self, provider: Arc<dyn PersonalMemoryProvider>) -> Self {
        self.personal_memory = Some(provider);
        self
    }

    pub fn with_moderation(mut self, runtime: Arc<dyn ModerationRuntime>) -> Self {
        self.moderation = Some(runtime);
        self
    }

    pub fn with_stickers(mut self, runtime: Arc<dyn StickerRuntime>) -> Self {
        self.stickers = Some(runtime);
        self
    }

    pub fn with_model_selector(mut self, selector: Arc<dyn ModelSelector>) -> Self {
        self.models = Some(selector);
        self
    }

    /// 接入接梗（cue）：命中群内约定时附加到 system prompt 末尾。
    pub fn with_cues(mut self, provider: Arc<dyn CueProvider>) -> Self {
        self.cues = Some(provider);
        self
    }

    /// 本轮参与匹配的文本：当前消息 + 被引用消息。
    async fn cue_hits(&self, ctx: &IncomingChatContext) -> Vec<CueHint> {
        let Some(provider) = self.cues.as_ref() else {
            return Vec::new();
        };
        let text = match ctx.reply_to_message_text.as_deref() {
            Some(reply) if !reply.trim().is_empty() => {
                format!("{}\n{}", ctx.message_text, reply)
            }
            _ => ctx.message_text.clone(),
        };
        if text.trim().is_empty() {
            return Vec::new();
        }
        provider.match_cues(ctx.chat_id, &text).await
    }

    async fn selected_model(&self, chat_id: i64) -> String {
        match self.models.as_ref() {
            Some(selector) => selector
                .selected_model(chat_id)
                .await
                .filter(|model| {
                    self.agent.models.is_empty()
                        || self.agent.models.iter().any(|allowed| allowed.id == *model)
                })
                .unwrap_or_else(|| self.agent.default_model.clone()),
            None => self.agent.default_model.clone(),
        }
    }

    fn chat_model_candidates(&self, selected_model: &str) -> Vec<ModelTarget> {
        self.client
            .provider_router()
            .candidates(selected_model, &self.agent.fallback_models)
    }

    async fn tool_config(&self, chat_id: i64) -> rmiobot_config::AgentToolsConfig {
        let mut tools = self.agent.tools.clone();
        if let Some(selector) = self.models.as_ref() {
            if !selector.web_tools_enabled(chat_id).await {
                tools.websearch_enabled = false;
                tools.webfetch_enabled = false;
                tools.weather_enabled = false;
            }
        }
        tools
    }

    async fn moderation_tools_enabled(&self, ctx: &IncomingChatContext) -> bool {
        if !ctx.chat_type.is_group_like() || self.moderation.is_none() {
            return false;
        }
        match self.models.as_ref() {
            Some(selector) => selector.moderation_tools_enabled(ctx.chat_id).await,
            None => true,
        }
    }

    /// 仅取配置允许的最近短期记忆轮数；无 provider 或配置为 0 时返回空。
    async fn fetch_history(&self, chat_id: i64) -> Vec<HistoryTurn> {
        let Some(provider) = self.history.as_ref() else {
            return Vec::new();
        };
        let max_turns = self.perf.short_term_memory_rounds.saturating_mul(2);
        if max_turns == 0 {
            return Vec::new();
        }
        // 多取一些只用于过滤内部工具痕迹；最终注入仍严格限制为 max_turns。
        let fetch_n = self.agent.messages_threshold.max(max_turns);
        let turns: Vec<_> = provider
            .recent_history(chat_id, fetch_n)
            .await
            .into_iter()
            .filter(|turn| {
                !turn.content.contains("<tool_use>")
                    && !turn.content.contains("<tool_calls:")
                    && !turn.content.contains("<tool_call:")
            })
            .collect();
        let turns = limit_short_term_memory(turns, self.perf.short_term_memory_rounds);
        apply_history_char_budget(turns, self.agent.history_max_chars)
    }

    async fn prompt_bundle(&self, ctx: &IncomingChatContext) -> PromptBundle {
        let session_persona = async {
            match self.models.as_ref() {
                Some(selector) => selector.system_prompt(ctx.chat_id).await,
                None => None,
            }
        };
        let personal_memory = async {
            match self.personal_memory.as_ref() {
                Some(provider) => Some(provider.context_for(ctx.user_id, ctx.chat_id).await),
                None => None,
            }
        };
        let cue_hits = self.cue_hits(ctx);
        let (session_persona, personal_memory, cue_hits) =
            tokio::join!(session_persona, personal_memory, cue_hits);
        let mut bundle = PromptBundle::build(PromptInput {
            configured_system_prompt: &self.agent.system_prompt,
            bot_nickname: &self.perf.bot_nickname,
            session_persona: session_persona.as_deref(),
            personal_memory: personal_memory.as_ref(),
            context: ctx,
            limits: PromptLimits::from(&self.agent),
        });
        // 接梗注入：只在命中时追加，最多 3 条，且只给真正注入的那几条记命中。
        let cue_section = render_cue_section(&cue_hits);
        if !cue_section.is_empty() {
            bundle.system.push_str(&cue_section);
            if let Some(provider) = self.cues.as_ref() {
                for hint in cue_hits.iter().take(MAX_INJECTED_CUES) {
                    provider.record_hit(hint.id).await;
                }
            }
            debug!(
                chat_id = ctx.chat_id,
                cues = cue_hits.len().min(MAX_INJECTED_CUES),
                "cue hints injected"
            );
        }
        bundle
    }

    fn fallback_simple_reply(&self, ctx: &IncomingChatContext) -> DispatchResult {
        let text = match_simple_reply(&ctx.message_text)
            .unwrap_or_else(|| "暂时无法连接模型，请稍后再试。".to_string());
        DispatchResult {
            response_text: text.clone(),
            delivery_mode: ReplyDeliveryMode::MultiSegment,
            mod_note: None,
            error: Some("llm_fallback".into()),
            full_output: text,
        }
    }

    /// 流式优先：`agent.streaming=true` 时走真 SSE token 流，失败回退非流式。
    async fn chat_maybe_stream(
        &self,
        prompt: &PromptBundle,
        history: Vec<HistoryTurn>,
        timeout_sec: u64,
        stream_tx: Option<mpsc::Sender<String>>,
        target: &ModelTarget,
    ) -> Result<String, RoutedLlmError> {
        let req = LlmChatRequest {
            system_prompt: prompt.system.clone(),
            history,
            user_message: prompt.user.clone(),
            timeout_sec,
        };
        if self.agent.streaming {
            // 2026-08 真流式决策：校验 SSE 前缀后立即转发，完整校验仍在结束时执行。
            // 这样保留低 TTFT，同时阻止超长输出和已知内部标记继续抵达 Telegram。
            let (tx, relay) = live_stream_relay(stream_tx.clone(), self.agent.max_output_chars);
            let stream_result = self
                .client
                .chat_stream_target_with_timeouts(
                    target,
                    req.clone(),
                    tx,
                    Duration::from_secs(self.perf.stream_first_token_timeout_sec.max(1)),
                    Duration::from_secs(self.perf.stream_idle_timeout_sec.max(1)),
                )
                .await;
            let relay_error = relay.await.ok().flatten();
            match stream_result {
                Ok(text) => {
                    if let Some(reason) = relay_error {
                        return Err(LlmError::StreamInterrupted {
                            partial_output: text,
                            reason,
                        }
                        .into());
                    }
                    if let Err(reason) = validate_model_output(&text, self.agent.max_output_chars) {
                        notify_stream_interrupted(&stream_tx).await;
                        return Err(LlmError::StreamInterrupted {
                            partial_output: text,
                            reason,
                        }
                        .into());
                    }
                    return Ok(text);
                }
                Err(RoutedLlmError::Llm(LlmError::StreamInterrupted {
                    partial_output,
                    reason,
                })) => {
                    warn!(%reason, "SSE 已输出部分内容后中断，不重试模型");
                    notify_stream_interrupted(&stream_tx).await;
                    return Err(LlmError::StreamInterrupted {
                        partial_output,
                        reason,
                    }
                    .into());
                }
                Err(RoutedLlmError::Llm(e @ LlmError::Parse(_))) => {
                    warn!(?e, "SSE 流式失败，回退非流式");
                }
                Err(e) => return Err(e),
            }
        }
        let text = self.client.chat_target(target, req).await?;
        validate_model_output(&text, self.agent.max_output_chars).map_err(LlmError::Parse)?;
        Ok(text)
    }

    async fn chat_with_fallbacks(
        &self,
        prompt: &PromptBundle,
        history: Vec<HistoryTurn>,
        timeout_sec: u64,
        stream_tx: Option<mpsc::Sender<String>>,
        selected_model: &str,
    ) -> Result<String, LlmError> {
        let candidates = self.chat_model_candidates(selected_model);
        let candidate_count = candidates.len();
        for (index, target) in candidates.into_iter().enumerate() {
            let result = self
                .chat_maybe_stream(
                    prompt,
                    history.clone(),
                    timeout_sec,
                    stream_tx.clone(),
                    &target,
                )
                .await;
            match &result {
                Ok(_) => {
                    self.client
                        .model_health()
                        .record_success(&target.logical_id)
                        .await
                }
                Err(RoutedLlmError::Llm(error)) => {
                    self.client
                        .model_health()
                        .record_llm_error(&target.logical_id, error)
                        .await
                }
                Err(RoutedLlmError::ProviderUnavailable(error)) => {
                    self.client
                        .model_health()
                        .record_provider_unavailable(&target.logical_id, error)
                        .await
                }
            }
            match result {
                Ok(text) => return Ok(text),
                Err(RoutedLlmError::ProviderUnavailable(error)) if index + 1 < candidate_count => {
                    warn!(
                        model_id = %target.logical_id,
                        provider = %target.provider_name,
                        next_attempt = index + 2,
                        ?error,
                        "Provider 当前不可用，尝试下一顺位"
                    );
                }
                Err(RoutedLlmError::Llm(error))
                    if index + 1 < candidate_count && is_safe_fallback_error(&error) =>
                {
                    warn!(
                        model_id = %target.logical_id,
                        provider = %target.provider_name,
                        next_attempt = index + 2,
                        ?error,
                        "普通对话模型失败，尝试安全回退"
                    );
                }
                Err(RoutedLlmError::Llm(error)) => return Err(error),
                Err(RoutedLlmError::ProviderUnavailable(error)) => {
                    return Err(LlmError::Unavailable(error.to_string()));
                }
            }
        }
        Err(LlmError::NotConfigured("没有可用的聊天模型".into()))
    }

    async fn chat_with_tools(
        &self,
        prompt: &PromptBundle,
        history: &[HistoryTurn],
        ctx: &IncomingChatContext,
        stream_tx: Option<mpsc::Sender<String>>,
        target: &ModelTarget,
    ) -> Result<String, RoutedLlmError> {
        let lease = self.client.provider_router().acquire(target).await?;
        let prov = target.provider();
        if prov.url.trim().is_empty()
            || prov.api_key.trim().is_empty()
            || prov.api_type != "chat_completions"
        {
            let _ = self
                .client
                .provider_router()
                .record_failure(lease, ProviderFailure::ModelOrRequest)
                .await;
            return Err(LlmError::NotConfigured(format!(
                "provider `{}` 未配置 OpenAI Chat Completions",
                target.provider_name
            ))
            .into());
        }
        let url = format!("{}/chat/completions", prov.url.trim_end_matches('/'));
        let tool_config = self.tool_config(ctx.chat_id).await;
        let executor = build_executor_with_context(
            self.client.http_client().clone(),
            ToolExecutionContext {
                chat_id: ctx.chat_id,
                operator_user_id: ctx.user_id,
                operator_is_anonymous_admin: ctx.operator_is_anonymous_admin,
                reply_to_message_id: ctx.reply_to_message_id,
                reply_to_user_id: ctx.reply_to_user_id,
                history: self.history.clone(),
                moderation: self.moderation.clone(),
                stickers: self.stickers.clone(),
                config: tool_config.clone(),
            },
        );
        let moderation_enabled = self.moderation_tools_enabled(ctx).await;
        let sticker_enabled = match self.stickers.as_ref() {
            Some(runtime) => runtime.is_available(ctx.chat_id).await,
            None => false,
        };
        let specs =
            build_tool_specs_with_runtime(&tool_config, moderation_enabled, sticker_enabled);
        let prompt = prompt.with_tool_policy(ctx, &specs);
        debug!(
            prompt_version = prompt.version,
            sections = ?prompt.section_sizes(),
            "已组装工具模式 prompt"
        );
        let req = ToolLoopRequest {
            url: &url,
            api_key: &prov.api_key,
            model: &target.upstream_id,
            system_prompt: &prompt.system,
            history,
            user_message: &prompt.user,
            tools: &specs,
            max_rounds: self.agent.tools.max_iterations,
            timeout_sec: self.perf.chat_tools_timeout_sec,
            max_output_tokens: self.agent.max_output_tokens.max(1),
            temperature: self.agent.temperature,
        };
        let result = if self.agent.streaming {
            let (tx, relay) = live_stream_relay(stream_tx.clone(), self.agent.max_output_chars);
            let result = run_tool_loop_stream(
                self.client.http_client(),
                &req,
                &executor,
                tx,
                ToolStreamTimeouts::new(
                    Duration::from_secs(self.perf.stream_first_token_timeout_sec.max(1)),
                    Duration::from_secs(self.perf.stream_idle_timeout_sec.max(1)),
                )
                .with_after_tool_first_token(Duration::from_secs(
                    self.perf.stream_after_tool_first_token_timeout_sec.max(1),
                )),
            )
            .await;
            let relay_error = relay.await.ok().flatten();
            match result {
                Ok(text) => {
                    if let Some(reason) = relay_error {
                        Err(ToolLoopError::Partial {
                            partial_output: text,
                            reason,
                        })
                    } else if let Err(reason) =
                        validate_model_output(&text, self.agent.max_output_chars)
                    {
                        notify_stream_interrupted(&stream_tx).await;
                        Err(ToolLoopError::Partial {
                            partial_output: text,
                            reason,
                        })
                    } else {
                        Ok(text)
                    }
                }
                Err(error) => {
                    if matches!(error, ToolLoopError::Partial { .. }) {
                        notify_stream_interrupted(&stream_tx).await;
                    }
                    Err(error)
                }
            }
        } else {
            match run_tool_loop(self.client.http_client(), &req, &executor).await {
                Ok(text) => validate_model_output(&text, self.agent.max_output_chars)
                    .map(|()| text)
                    .map_err(ToolLoopError::Parse),
                Err(error) => Err(error),
            }
        };
        match result {
            Ok(text) => {
                self.client.provider_router().record_success(lease).await;
                Ok(text)
            }
            Err(error) => {
                let failure = provider_failure_from_tool_loop(&error);
                let _ = self
                    .client
                    .provider_router()
                    .record_failure(lease, failure)
                    .await;
                Err(llm_error_from_tool_loop(error).into())
            }
        }
    }

    /// 模型选择是唯一入口：所选模型始终先尝试，失败后才进入统一 fallback。
    /// 所有聊天模型都遵循统一的 tools 与 streaming 调用契约。
    async fn chat_with_tool_fallbacks(
        &self,
        prompt: &PromptBundle,
        history: &[HistoryTurn],
        ctx: &IncomingChatContext,
        stream_tx: Option<mpsc::Sender<String>>,
        selected_model: &str,
    ) -> Result<String, LlmError> {
        let candidates = self.chat_model_candidates(selected_model);
        let candidate_count = candidates.len();
        for (index, target) in candidates.into_iter().enumerate() {
            let result = self
                .chat_with_tools(prompt, history, ctx, stream_tx.clone(), &target)
                .await;
            match &result {
                Ok(_) => {
                    self.client
                        .model_health()
                        .record_success(&target.logical_id)
                        .await
                }
                Err(RoutedLlmError::Llm(error)) => {
                    self.client
                        .model_health()
                        .record_llm_error(&target.logical_id, error)
                        .await
                }
                Err(RoutedLlmError::ProviderUnavailable(error)) => {
                    self.client
                        .model_health()
                        .record_provider_unavailable(&target.logical_id, error)
                        .await
                }
            }
            match result {
                Ok(text) if !text.trim().is_empty() => return Ok(text),
                Ok(_) if index + 1 < candidate_count => {
                    warn!(
                        model_id = %target.logical_id,
                        provider = %target.provider_name,
                        next_attempt = index + 2,
                        "模型返回空内容，尝试统一安全回退"
                    );
                }
                Ok(_) => return Err(LlmError::Parse("模型返回空内容".into())),
                Err(RoutedLlmError::ProviderUnavailable(error)) if index + 1 < candidate_count => {
                    warn!(
                        model_id = %target.logical_id,
                        provider = %target.provider_name,
                        next_attempt = index + 2,
                        ?error,
                        "Provider 当前不可用，尝试统一下一顺位"
                    );
                }
                Err(RoutedLlmError::Llm(error))
                    if index + 1 < candidate_count && is_safe_fallback_error(&error) =>
                {
                    warn!(
                        model_id = %target.logical_id,
                        provider = %target.provider_name,
                        next_attempt = index + 2,
                        ?error,
                        "模型调用失败，尝试统一安全回退"
                    );
                }
                Err(RoutedLlmError::Llm(LlmError::StreamInterrupted {
                    partial_output,
                    reason,
                })) => {
                    warn!(
                        model_id = %target.logical_id,
                        provider = %target.provider_name,
                        %reason,
                        "SSE 已输出部分内容后中断，不重放模型调用"
                    );
                    return Ok(partial_output);
                }
                Err(RoutedLlmError::Llm(error)) => return Err(error),
                Err(RoutedLlmError::ProviderUnavailable(error)) => {
                    return Err(LlmError::Unavailable(error.to_string()));
                }
            }
        }
        Err(LlmError::NotConfigured("没有可用的聊天模型".into()))
    }
}

impl DefaultLlmInvoker {
    async fn dispatch_direct_reply_moderation(
        &self,
        ctx: &IncomingChatContext,
    ) -> Option<DispatchResult> {
        if !self.agent.tools.enabled || !self.moderation_tools_enabled(ctx).await {
            return None;
        }
        let arguments = direct_reply_moderation_arguments(ctx)?;
        let runtime = self.moderation.as_ref()?;
        info!(
            chat_id = ctx.chat_id,
            operator_user_id = ctx.user_id,
            reply_to_user_id = ?ctx.reply_to_user_id,
            reply_to_message_id = ?ctx.reply_to_message_id,
            "明确的引用群管指令由运行时直接执行"
        );
        let result = runtime
            .execute(
                ctx.chat_id,
                ctx.user_id,
                ctx.operator_is_anonymous_admin,
                &arguments,
            )
            .await;
        let (text, error) = match result {
            Ok(text) => (text, None),
            Err(error) => (error.clone(), Some(error)),
        };
        Some(DispatchResult {
            response_text: text.clone(),
            delivery_mode: ReplyDeliveryMode::MultiSegment,
            mod_note: None,
            error,
            full_output: text,
        })
    }

    async fn dispatch_inner(
        &self,
        ctx: &IncomingChatContext,
        stream_tx: Option<mpsc::Sender<String>>,
    ) -> DispatchResult {
        if !self.agent.enabled {
            return self.fallback_simple_reply(ctx);
        }
        if let Some(result) = self.dispatch_direct_reply_moderation(ctx).await {
            return result;
        }

        let prompt = self.prompt_bundle(ctx).await;
        debug!(
            prompt_version = prompt.version,
            sections = ?prompt.section_sizes(),
            "已组装基础 prompt"
        );
        let tools_enabled = self.agent.tools.enabled;
        if tools_enabled {
            debug!(
                chat_id = ctx.chat_id,
                "进入统一 Agent 工具循环，由模型自动选择工具"
            );
        }
        let timeout = if tools_enabled {
            self.perf.chat_tools_timeout_sec
        } else {
            self.perf.chat_timeout_sec
        };

        let history = self.fetch_history(ctx.chat_id).await;
        let selected_model = self.selected_model(ctx.chat_id).await;
        let llm_result: Result<String, LlmError> = if tools_enabled {
            self.chat_with_tool_fallbacks(&prompt, &history, ctx, stream_tx, &selected_model)
                .await
        } else {
            self.chat_with_fallbacks(&prompt, history, timeout, stream_tx, &selected_model)
                .await
        };

        match llm_result {
            Ok(text) => {
                let trimmed = text.trim().to_string();
                DispatchResult {
                    response_text: trimmed.clone(),
                    delivery_mode: if ctx.chat_type.is_group_like() {
                        ReplyDeliveryMode::MultiSegment
                    } else {
                        ReplyDeliveryMode::Stream
                    },
                    mod_note: None,
                    error: None,
                    full_output: trimmed,
                }
            }
            Err(e) => {
                warn!(?e, chat_id = ctx.chat_id, "LLM dispatch failed");
                let user_msg = OpenAiClient::user_visible_error(&e);
                DispatchResult {
                    response_text: user_msg.clone(),
                    delivery_mode: ReplyDeliveryMode::MultiSegment,
                    mod_note: None,
                    error: Some(user_msg.clone()),
                    full_output: user_msg,
                }
            }
        }
    }
}

fn direct_reply_moderation_arguments(ctx: &IncomingChatContext) -> Option<String> {
    let text = ctx.message_text.trim();
    if text.is_empty()
        || text.ends_with('吗')
        || text.ends_with('?')
        || text.ends_with('？')
        || ["不要", "别", "不用", "取消", "能不能", "可以吗", "怎么"]
            .iter()
            .any(|word| text.contains(word))
    {
        return None;
    }

    let action = if text.contains("解除禁言")
        || text.contains("取消禁言")
        || text.contains("解禁言")
        || text.contains("解除闭麦")
    {
        "unmute"
    } else if text.contains("禁言") || text.contains("闭麦") {
        "mute"
    } else if text.contains("封禁") || text.contains("拉黑") {
        "ban"
    } else if text.contains("踢出") || text.contains("踢掉") || text.contains("移出群") {
        "kick"
    } else if text.contains("警告") {
        "warn"
    } else if text.contains("删除消息")
        || text.contains("删消息")
        || text.contains("删除这条")
        || text.contains("删掉这条")
        || text.contains("撤回这条")
    {
        "delete"
    } else {
        return None;
    };

    let mut arguments = serde_json::json!({ "action": action });
    if action == "delete" {
        arguments["message_id"] = serde_json::json!(ctx.reply_to_message_id?);
    } else {
        arguments["target_user_id"] = serde_json::json!(ctx.reply_to_user_id?);
    }
    if action == "mute" {
        arguments["duration_sec"] = serde_json::json!(parse_mute_seconds(text).unwrap_or(600));
    }
    serde_json::to_string(&arguments).ok()
}

fn parse_mute_seconds(text: &str) -> Option<u64> {
    for (unit, multiplier) in [
        ("秒", 1_u64),
        ("分钟", 60),
        ("分", 60),
        ("小时", 3600),
        ("天", 86_400),
    ] {
        let Some(unit_index) = text.find(unit) else {
            continue;
        };
        let digits_reversed = text[..unit_index]
            .chars()
            .rev()
            .take_while(|character| character.is_ascii_digit())
            .collect::<String>();
        if digits_reversed.is_empty() {
            continue;
        }
        let digits = digits_reversed.chars().rev().collect::<String>();
        let value = digits.parse::<u64>().ok()?;
        return value
            .checked_mul(multiplier)
            .map(|seconds| seconds.clamp(30, 2_592_000));
    }
    None
}

#[async_trait]
impl LlmInvoker for DefaultLlmInvoker {
    async fn invoke(&self, ctx: &IncomingChatContext) -> DispatchResult {
        self.dispatch_inner(ctx, None).await
    }

    async fn invoke_stream(
        &self,
        ctx: &IncomingChatContext,
        stream_tx: Option<mpsc::Sender<String>>,
    ) -> DispatchResult {
        self.dispatch_inner(ctx, stream_tx).await
    }
}

fn llm_error_from_tool_loop(e: ToolLoopError) -> LlmError {
    match e {
        ToolLoopError::Timeout
        | ToolLoopError::FirstTokenTimeout
        | ToolLoopError::TokenIdleTimeout => LlmError::Timeout,
        ToolLoopError::Http {
            status: 401 | 403, ..
        } => LlmError::Unauthorized,
        ToolLoopError::Http { status, body } => LlmError::Http { status, body },
        ToolLoopError::Partial {
            partial_output,
            reason,
        } => LlmError::StreamInterrupted {
            partial_output,
            reason,
        },
        ToolLoopError::SafeToolOutput { output, reason } => LlmError::StreamInterrupted {
            partial_output: output,
            reason,
        },
        ToolLoopError::Parse(s) => LlmError::Parse(s),
        ToolLoopError::Tool(s) => LlmError::ToolAfterExecution(s),
    }
}

fn provider_failure_from_tool_loop(error: &ToolLoopError) -> ProviderFailure {
    match error {
        ToolLoopError::Timeout
        | ToolLoopError::FirstTokenTimeout
        | ToolLoopError::TokenIdleTimeout => ProviderFailure::Timeout,
        ToolLoopError::Http {
            status: 401 | 403, ..
        } => ProviderFailure::Unauthorized,
        ToolLoopError::Http { status: 429, .. } => {
            ProviderFailure::RateLimited { retry_after: None }
        }
        ToolLoopError::Http { status, .. } if (500..=599).contains(status) => {
            ProviderFailure::Server { status: *status }
        }
        ToolLoopError::Http { .. } => ProviderFailure::ModelOrRequest,
        ToolLoopError::Partial { .. } | ToolLoopError::SafeToolOutput { .. } => {
            ProviderFailure::StreamInterrupted
        }
        ToolLoopError::Parse(_) | ToolLoopError::Tool(_) => ProviderFailure::InvalidResponse,
    }
}

fn is_safe_fallback_error(error: &LlmError) -> bool {
    match error {
        // Unauthorized 发生在上游接受请求前；工具执行后的错误会被包装为
        // ToolAfterExecution，因此这里允许安全切换 Provider，不会重放副作用。
        LlmError::Timeout | LlmError::Parse(_) | LlmError::Unauthorized => true,
        LlmError::Http { status, .. } => {
            matches!(*status, 404 | 408 | 409 | 410 | 425 | 429) || (500..=599).contains(status)
        }
        LlmError::NotConfigured(_)
        | LlmError::Unavailable(_)
        | LlmError::ToolAfterExecution(_)
        | LlmError::StreamInterrupted { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmiobot_config::{AgentModelConfig, AgentProviderConfig};
    use rmiobot_core::{ChatType, TriggerKind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    #[tokio::test]
    async fn live_stream_relay_forwards_before_provider_finishes() {
        let (destination_tx, mut destination_rx) = mpsc::channel(4);
        let (provider_tx, relay) = live_stream_relay(Some(destination_tx), 100);
        provider_tx.send("你".into()).await.expect("provider send");
        assert_eq!(destination_rx.recv().await.as_deref(), Some("你"));
        provider_tx.send("好".into()).await.expect("provider send");
        assert_eq!(destination_rx.recv().await.as_deref(), Some("好"));
        drop(provider_tx);
        assert_eq!(relay.await.expect("relay"), None);
    }

    #[tokio::test]
    async fn live_stream_relay_stops_at_incremental_guard() {
        let (destination_tx, mut destination_rx) = mpsc::channel(4);
        let (provider_tx, relay) = live_stream_relay(Some(destination_tx), 3);
        provider_tx.send("123".into()).await.expect("provider send");
        assert_eq!(destination_rx.recv().await.as_deref(), Some("123"));
        provider_tx.send("4".into()).await.expect("provider send");
        drop(provider_tx);
        assert_eq!(
            destination_rx.recv().await.as_deref(),
            Some(STREAM_INTERRUPTED_NOTICE)
        );
        assert!(relay.await.expect("relay").is_some());
    }

    struct PolicySelector {
        moderation: bool,
        web: bool,
    }

    #[async_trait]
    impl ModelSelector for PolicySelector {
        async fn selected_model(&self, _chat_id: i64) -> Option<String> {
            None
        }

        async fn web_tools_enabled(&self, _chat_id: i64) -> bool {
            self.web
        }

        async fn moderation_tools_enabled(&self, _chat_id: i64) -> bool {
            self.moderation
        }
    }

    struct NoopModeration;

    #[async_trait]
    impl ModerationRuntime for NoopModeration {
        async fn execute(
            &self,
            _chat_id: i64,
            _operator_user_id: i64,
            _operator_is_anonymous_admin: bool,
            _arguments: &str,
        ) -> Result<String, String> {
            Ok("ok".into())
        }
    }

    struct ModerationCall {
        chat_id: i64,
        operator_user_id: i64,
        anonymous_admin: bool,
        arguments: String,
    }

    #[derive(Clone, Default)]
    struct RecordingModeration {
        calls: Arc<Mutex<Vec<ModerationCall>>>,
    }

    #[async_trait]
    impl ModerationRuntime for RecordingModeration {
        async fn execute(
            &self,
            chat_id: i64,
            operator_user_id: i64,
            operator_is_anonymous_admin: bool,
            arguments: &str,
        ) -> Result<String, String> {
            self.calls
                .lock()
                .expect("recording lock")
                .push(ModerationCall {
                    chat_id,
                    operator_user_id,
                    anonymous_admin: operator_is_anonymous_admin,
                    arguments: arguments.to_string(),
                });
            Ok("已封禁目标用户".into())
        }
    }

    struct SequenceResponder {
        counter: Arc<AtomicUsize>,
        templates: Vec<serde_json::Value>,
    }

    struct RequireToolSchemaResponder;

    struct RejectStickerSchemaResponder;

    struct UnavailableSticker;

    struct NoMatchSticker;

    #[async_trait]
    impl StickerRuntime for UnavailableSticker {
        async fn is_available(&self, _chat_id: i64) -> bool {
            false
        }

        async fn send(&self, _chat_id: i64, _query: &str) -> Result<String, String> {
            Ok("未发送".into())
        }
    }

    #[async_trait]
    impl StickerRuntime for NoMatchSticker {
        async fn send(&self, _chat_id: i64, _query: &str) -> Result<String, String> {
            Ok("未发送表情包：当前群没有语义候选，请直接文字回复。".into())
        }
    }

    impl Respond for RequireToolSchemaResponder {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let body = String::from_utf8_lossy(&request.body);
            if body.contains("\"tools\"") {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{"message": {"content": "统一工具协议"}}]
                }))
            } else {
                ResponseTemplate::new(400).set_body_string("missing tools schema")
            }
        }
    }

    impl Respond for RejectStickerSchemaResponder {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let body = String::from_utf8_lossy(&request.body);
            if body.contains("send_sticker") {
                ResponseTemplate::new(400).set_body_string("sticker tool must be hidden")
            } else {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{"message": {"content": "库存不足时正常文字回复"}}]
                }))
            }
        }
    }

    impl Respond for SequenceResponder {
        fn respond(&self, _: &Request) -> ResponseTemplate {
            let idx = self.counter.fetch_add(1, Ordering::SeqCst);
            let body = self
                .templates
                .get(idx)
                .or_else(|| self.templates.last())
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            ResponseTemplate::new(200).set_body_json(body)
        }
    }

    fn sequence(templates: Vec<serde_json::Value>) -> SequenceResponder {
        SequenceResponder {
            counter: Arc::new(AtomicUsize::new(0)),
            templates,
        }
    }

    fn sample_ctx() -> IncomingChatContext {
        IncomingChatContext {
            user_id: 1,
            sender_name: Some("Alice".into()),
            sender_username: Some("alice".into()),
            chat_id: 100,
            chat_type: ChatType::Supergroup,
            trusted_chat: None,
            message_id: 1,
            message_text: "你好".into(),
            reply_to_message_id: None,
            reply_to_user_id: None,
            reply_to_sender_name: None,
            reply_to_message_text: None,
            operator_is_anonymous_admin: false,
            has_voice: false,
            is_reply_to_bot: false,
            is_mention: true,
            has_wake_word: false,
            has_nickname_wake: false,
            is_follow_up: false,
            trigger_kind: TriggerKind::Explicit,
        }
    }

    #[test]
    fn parses_direct_reply_mute_duration() {
        let mut ctx = sample_ctx();
        ctx.message_text = "给这个用户禁言10分钟 喵".into();
        ctx.reply_to_user_id = Some(88);
        let arguments = direct_reply_moderation_arguments(&ctx).expect("moderation arguments");
        let value: serde_json::Value = serde_json::from_str(&arguments).expect("json");

        assert_eq!(value["action"], "mute");
        assert_eq!(value["target_user_id"], 88);
        assert_eq!(value["duration_sec"], 600);
    }

    #[test]
    fn parses_direct_reply_unmute_before_mute_keyword() {
        let mut ctx = sample_ctx();
        ctx.message_text = "给这个用户解除禁言".into();
        ctx.reply_to_user_id = Some(88);
        let arguments = direct_reply_moderation_arguments(&ctx).expect("moderation arguments");
        let value: serde_json::Value = serde_json::from_str(&arguments).expect("json");

        assert_eq!(value["action"], "unmute");
        assert_eq!(value["target_user_id"], 88);
        assert!(value.get("duration_sec").is_none());
    }

    #[test]
    fn direct_reply_moderation_rejects_questions_and_missing_reply() {
        let mut ctx = sample_ctx();
        ctx.message_text = "可以禁言这个用户吗".into();
        ctx.reply_to_user_id = Some(88);
        assert!(direct_reply_moderation_arguments(&ctx).is_none());

        ctx.message_text = "禁言这个用户10分钟".into();
        ctx.reply_to_user_id = None;
        assert!(direct_reply_moderation_arguments(&ctx).is_none());
    }

    #[tokio::test]
    async fn explicit_reply_moderation_bypasses_model() {
        let moderation = RecordingModeration::default();
        let calls = moderation.calls.clone();
        let agent = AgentConfig {
            enabled: true,
            tools: rmiobot_config::AgentToolsConfig {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let dispatcher = DefaultLlmInvoker::new(
            OpenAiClient::new(agent.clone()),
            agent,
            PerformanceConfig::default(),
        )
        .with_model_selector(Arc::new(PolicySelector {
            moderation: true,
            web: false,
        }))
        .with_moderation(Arc::new(moderation));
        let mut ctx = sample_ctx();
        ctx.chat_id = -100;
        ctx.user_id = 42;
        ctx.message_text = "给这个用户禁言10分钟 喵".into();
        ctx.reply_to_message_id = Some(7);
        ctx.reply_to_user_id = Some(88);

        let result = dispatcher.invoke(&ctx).await;
        assert_eq!(result.response_text, "已封禁目标用户");
        let calls = calls.lock().expect("recording lock");
        assert_eq!(calls.len(), 1);
        let arguments: serde_json::Value =
            serde_json::from_str(&calls[0].arguments).expect("arguments json");
        assert_eq!(arguments["action"], "mute");
        assert_eq!(arguments["target_user_id"], 88);
        assert_eq!(arguments["duration_sec"], 600);
    }

    #[tokio::test]
    async fn model_selects_current_time_from_full_tool_list() {
        let server = MockServer::start().await;
        let tool_call = serde_json::json!([{
            "id": "call_time",
            "type": "function",
            "function": { "name": "current_time", "arguments": "{}" }
        }]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"stream\":false"))
            .and(body_string_contains("\"name\":\"current_time\""))
            .and(body_string_contains("\"name\":\"newssearch\""))
            .respond_with(sequence(vec![
                serde_json::json!({
                    "choices": [{ "message": { "content": null, "tool_calls": tool_call } }]
                }),
                serde_json::json!({
                    "choices": [{ "message": { "content": "现在是东八区星期日早上。" } }]
                }),
            ]))
            .expect(2)
            .mount(&server)
            .await;
        let mut agent = AgentConfig {
            backend: AgentProviderConfig {
                name: "default".into(),
                url: server.uri(),
                api_key: "k".into(),
                api_type: "chat_completions".into(),
                priority: 0,
            },
            default_model: "tool-model".into(),
            streaming: false,
            ..AgentConfig::default()
        };
        agent.tools.enabled = true;
        agent.tools.websearch_url = "http://127.0.0.1:3939/search".into();
        let client = OpenAiClient::new(agent.clone());
        let dispatcher = DefaultLlmInvoker::new(client, agent, PerformanceConfig::default());
        let mut ctx = sample_ctx();
        ctx.message_text = "现在几点了".into();

        let result = dispatcher.invoke(&ctx).await;

        assert_eq!(result.response_text, "现在是东八区星期日早上。");
        assert!(!result.response_text.contains("<tool_use>"));
        assert!(result.error.is_none());
    }

    #[test]
    fn fallback_candidates_preserve_order_and_remove_duplicates() {
        let mut agent = AgentConfig {
            default_model: "primary".into(),
            fallback_models: vec![
                "openrouter/free".into(),
                "primary".into(),
                "backup".into(),
                "openrouter/free".into(),
            ],
            ..AgentConfig::default()
        };
        let dispatcher = DefaultLlmInvoker::new(
            OpenAiClient::new(agent.clone()),
            agent.clone(),
            PerformanceConfig::default(),
        );
        assert_eq!(
            dispatcher
                .chat_model_candidates("primary")
                .into_iter()
                .map(|target| target.logical_id)
                .collect::<Vec<_>>(),
            vec!["primary", "openrouter/free", "backup"]
        );

        agent.fallback_models = vec!["openrouter/free".into(), "backup".into()];
        let dispatcher = DefaultLlmInvoker::new(
            OpenAiClient::new(agent.clone()),
            agent,
            PerformanceConfig::default(),
        );
        assert_eq!(
            dispatcher
                .chat_model_candidates("openrouter/free")
                .into_iter()
                .map(|target| target.logical_id)
                .collect::<Vec<_>>(),
            vec!["openrouter/free", "backup"]
        );
    }

    #[test]
    fn fallback_only_retries_safe_pre_output_errors() {
        assert!(is_safe_fallback_error(&LlmError::Timeout));
        assert!(is_safe_fallback_error(&LlmError::Http {
            status: 429,
            body: String::new(),
        }));
        assert!(is_safe_fallback_error(&LlmError::Http {
            status: 410,
            body: "model retired".into(),
        }));
        assert!(is_safe_fallback_error(&LlmError::Http {
            status: 503,
            body: String::new(),
        }));
        assert!(is_safe_fallback_error(&LlmError::Unauthorized));
        assert!(!is_safe_fallback_error(&LlmError::Http {
            status: 400,
            body: String::new(),
        }));
        assert!(!is_safe_fallback_error(&LlmError::StreamInterrupted {
            partial_output: "已输出".into(),
            reason: "connection reset".into(),
        }));
    }

    #[tokio::test]
    async fn group_policy_gates_moderation_tool_exposure() {
        let mut agent = AgentConfig::default();
        agent.tools.enabled = true;
        let client = OpenAiClient::new(agent.clone());
        let mut ctx = sample_ctx();
        ctx.message_text = "封禁这个用户".into();

        let disabled =
            DefaultLlmInvoker::new(client.clone(), agent.clone(), PerformanceConfig::default())
                .with_model_selector(Arc::new(PolicySelector {
                    moderation: false,
                    web: true,
                }))
                .with_moderation(Arc::new(NoopModeration));
        assert!(!disabled.moderation_tools_enabled(&ctx).await);

        let enabled = DefaultLlmInvoker::new(client, agent, PerformanceConfig::default())
            .with_model_selector(Arc::new(PolicySelector {
                moderation: true,
                web: true,
            }))
            .with_moderation(Arc::new(NoopModeration));
        assert!(enabled.moderation_tools_enabled(&ctx).await);
    }

    #[tokio::test]
    async fn semantic_sticker_tool_is_hidden_when_runtime_inventory_is_not_ready() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(RejectStickerSchemaResponder)
            .expect(1)
            .mount(&server)
            .await;
        let mut agent = AgentConfig {
            backend: AgentProviderConfig {
                name: "test".into(),
                url: server.uri(),
                api_key: "k".into(),
                api_type: "chat_completions".into(),
                priority: 0,
            },
            default_model: "test-model".into(),
            streaming: false,
            ..AgentConfig::default()
        };
        agent.tools.enabled = true;
        let dispatcher = DefaultLlmInvoker::new(
            OpenAiClient::new(agent.clone()),
            agent,
            PerformanceConfig::default(),
        )
        .with_stickers(Arc::new(UnavailableSticker));

        let result = dispatcher.invoke(&sample_ctx()).await;
        assert_eq!(result.response_text, "库存不足时正常文字回复");
        assert!(result.error.is_none());
    }

    #[tokio::test]
    async fn dispatcher_calls_llm() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "Rust 很棒"}}]
            })))
            .mount(&server)
            .await;

        let providers = vec![AgentProviderConfig {
            name: "default".into(),
            url: server.uri(),
            api_key: "k".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        }];
        let agent = AgentConfig {
            backend: providers.into_iter().next().expect("provider"),
            default_model: "gpt-4o-mini".into(),
            ..AgentConfig::default()
        };
        let client = OpenAiClient::new(agent.clone());
        let dispatcher = DefaultLlmInvoker::new(client, agent, PerformanceConfig::default());
        let result = dispatcher.invoke(&sample_ctx()).await;
        assert_eq!(result.response_text, "Rust 很棒");
        assert!(result.error.is_none());
    }

    #[tokio::test]
    async fn tools_enabled_applies_to_every_selected_chat_model() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"model\":\"chat-only\""))
            .respond_with(RequireToolSchemaResponder)
            .expect(1)
            .mount(&server)
            .await;

        let mut agent = AgentConfig {
            backend: AgentProviderConfig {
                name: "default".into(),
                url: server.uri(),
                api_key: "k".into(),
                api_type: "chat_completions".into(),
                priority: 0,
            },
            default_model: "chat-only".into(),
            tool_model: "ignored-fixed-tool-model".into(),
            models: vec![AgentModelConfig {
                id: "chat-only".into(),
                provider: "default".into(),
                upstream_id: "chat-only".into(),
                label: "Chat only".into(),
                vision: false,
            }],
            streaming: false,
            ..AgentConfig::default()
        };
        agent.tools.enabled = true;
        let dispatcher = DefaultLlmInvoker::new(
            OpenAiClient::new(agent.clone()),
            agent,
            PerformanceConfig::default(),
        );

        let result = dispatcher.invoke(&sample_ctx()).await;
        assert_eq!(result.response_text, "统一工具协议");
        assert!(result.error.is_none());
    }

    #[tokio::test]
    async fn tool_mode_falls_back_after_pre_execution_unauthorized() {
        let primary_server = MockServer::start().await;
        let fallback_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(403).set_body_string("Authorization failed"))
            .expect(1)
            .mount(&primary_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"model\":\"fallback-tools\""))
            .and(body_string_contains("\"tools\""))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "鉴权失败后回退成功"}}]
            })))
            .expect(1)
            .mount(&fallback_server)
            .await;

        let mut agent = AgentConfig {
            backend: AgentProviderConfig {
                name: "primary".into(),
                url: primary_server.uri(),
                api_key: "expired".into(),
                api_type: "chat_completions".into(),
                priority: 0,
            },
            providers: vec![AgentProviderConfig {
                name: "fallback".into(),
                url: fallback_server.uri(),
                api_key: "valid".into(),
                api_type: "chat_completions".into(),
                priority: 10,
            }],
            default_model: "selected-tools".into(),
            fallback_models: vec!["fallback-tools".into()],
            models: vec![
                AgentModelConfig {
                    id: "selected-tools".into(),
                    provider: "primary".into(),
                    upstream_id: "selected-tools".into(),
                    label: "Selected".into(),
                    vision: false,
                },
                AgentModelConfig {
                    id: "fallback-tools".into(),
                    provider: "fallback".into(),
                    upstream_id: "fallback-tools".into(),
                    label: "Fallback".into(),
                    vision: false,
                },
            ],
            streaming: false,
            ..AgentConfig::default()
        };
        agent.tools.enabled = true;
        let dispatcher = DefaultLlmInvoker::new(
            OpenAiClient::new(agent.clone()),
            agent,
            PerformanceConfig::default(),
        );

        let result = dispatcher.invoke(&sample_ctx()).await;
        assert_eq!(result.response_text, "鉴权失败后回退成功");
        assert!(result.error.is_none());
    }

    #[tokio::test]
    async fn dispatcher_falls_back_after_rate_limit() {
        let primary_server = MockServer::start().await;
        let nvidia_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"model\":\"primary\""))
            .respond_with(ResponseTemplate::new(429).set_body_string("rate limited"))
            .expect(1)
            .mount(&primary_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains(
                "\"model\":\"stepfun-ai/step-3.7-flash\"",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "回退成功"}}]
            })))
            .expect(1)
            .mount(&nvidia_server)
            .await;

        let agent = AgentConfig {
            backend: AgentProviderConfig {
                name: "openrouter".into(),
                url: primary_server.uri(),
                api_key: "k".into(),
                api_type: "chat_completions".into(),
                priority: 0,
            },
            providers: vec![AgentProviderConfig {
                name: "nvidia".into(),
                url: nvidia_server.uri(),
                api_key: "nv-k".into(),
                api_type: "chat_completions".into(),
                priority: 20,
            }],
            default_model: "primary".into(),
            fallback_models: vec!["nvidia-fast".into()],
            models: vec![
                AgentModelConfig {
                    id: "primary".into(),
                    provider: "openrouter".into(),
                    upstream_id: "primary".into(),
                    label: "Primary".into(),
                    vision: false,
                },
                AgentModelConfig {
                    id: "nvidia-fast".into(),
                    provider: "nvidia".into(),
                    upstream_id: "stepfun-ai/step-3.7-flash".into(),
                    label: "NVIDIA Step 3.7".into(),
                    vision: false,
                },
            ],
            streaming: false,
            ..AgentConfig::default()
        };
        let dispatcher = DefaultLlmInvoker::new(
            OpenAiClient::new(agent.clone()),
            agent,
            PerformanceConfig::default(),
        );
        let result = dispatcher.invoke(&sample_ctx()).await;
        assert_eq!(result.response_text, "回退成功");
        assert!(result.error.is_none());
    }

    struct StaticHistory(Vec<HistoryTurn>);

    #[async_trait]
    impl HistoryProvider for StaticHistory {
        async fn recent_history(&self, _chat_id: i64, _max: u32) -> Vec<HistoryTurn> {
            self.0.clone()
        }
    }

    #[tokio::test]
    async fn dispatcher_injects_history_into_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            // 历史中的早期消息应出现在请求体中。
            .and(body_string_contains("历史问题"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "带历史的回复"}}]
            })))
            .mount(&server)
            .await;

        let providers = vec![AgentProviderConfig {
            name: "default".into(),
            url: server.uri(),
            api_key: "k".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        }];
        let agent = AgentConfig {
            backend: providers.into_iter().next().expect("provider"),
            default_model: "gpt-4o-mini".into(),
            streaming: false,
            ..AgentConfig::default()
        };
        let client = OpenAiClient::new(agent.clone());
        let history = Arc::new(StaticHistory(vec![
            HistoryTurn {
                role: "user".into(),
                content: "历史问题".into(),
            },
            HistoryTurn {
                role: "assistant".into(),
                content: "历史回答".into(),
            },
        ]));
        let dispatcher = DefaultLlmInvoker::new(client, agent, PerformanceConfig::default())
            .with_history(history);
        let result = dispatcher.invoke(&sample_ctx()).await;
        assert_eq!(result.response_text, "带历史的回复");
    }

    #[tokio::test]
    async fn dispatcher_tool_loop_roundtrip() {
        let server = MockServer::start().await;
        let tool_call = serde_json::json!([{
            "id": "call_1",
            "type": "function",
            "function": { "name": "ping", "arguments": "{}" }
        }]);

        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"tool_choice\":\"auto\""))
            .and(body_string_contains("\"name\":\"current_time\""))
            .respond_with(sequence(vec![
                serde_json::json!({
                    "choices": [{ "message": { "content": null, "tool_calls": tool_call } }]
                }),
                serde_json::json!({
                    "choices": [{ "message": { "content": "工具链 OK" } }]
                }),
            ]))
            .expect(2)
            .mount(&server)
            .await;

        let providers = vec![AgentProviderConfig {
            name: "default".into(),
            url: server.uri(),
            api_key: "k".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        }];
        let agent = AgentConfig {
            backend: providers.into_iter().next().expect("provider"),
            default_model: "gpt-4o-mini".into(),
            streaming: false,
            tools: rmiobot_config::AgentToolsConfig {
                enabled: true,
                ..Default::default()
            },
            ..AgentConfig::default()
        };
        let client = OpenAiClient::new(agent.clone());
        let dispatcher = DefaultLlmInvoker::new(client, agent, PerformanceConfig::default());
        let result = dispatcher.invoke(&sample_ctx()).await;
        assert_eq!(result.response_text, "工具链 OK");
    }

    #[tokio::test]
    async fn sticker_lookup_miss_returns_to_model_instead_of_failing_the_turn() {
        let server = MockServer::start().await;
        let tool_call = serde_json::json!([{
            "id": "call_sticker",
            "type": "function",
            "function": { "name": "send_sticker", "arguments": "{\"query\":\"开心\"}" }
        }]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"name\":\"send_sticker\""))
            .respond_with(sequence(vec![
                serde_json::json!({
                    "choices": [{ "message": { "content": null, "tool_calls": tool_call } }]
                }),
                serde_json::json!({
                    "choices": [{ "message": { "content": "那我先用文字陪你开心一下。" } }]
                }),
            ]))
            .expect(2)
            .mount(&server)
            .await;

        let mut agent = AgentConfig {
            backend: AgentProviderConfig {
                name: "default".into(),
                url: server.uri(),
                api_key: "k".into(),
                api_type: "chat_completions".into(),
                priority: 0,
            },
            default_model: "tool-model".into(),
            streaming: false,
            ..AgentConfig::default()
        };
        agent.tools.enabled = true;
        let dispatcher = DefaultLlmInvoker::new(
            OpenAiClient::new(agent.clone()),
            agent,
            PerformanceConfig::default(),
        )
        .with_stickers(Arc::new(NoMatchSticker));

        let result = dispatcher.invoke(&sample_ctx()).await;
        assert_eq!(result.response_text, "那我先用文字陪你开心一下。");
        assert!(result.error.is_none());
    }

    #[tokio::test]
    async fn moderation_tool_receives_trusted_reply_context() {
        let server = MockServer::start().await;
        let tool_call = serde_json::json!([{
            "id": "call_mod",
            "type": "function",
            "function": {
                "name": "telegram_moderate",
                "arguments": "{\"action\":\"ban\",\"target_user_id\":88,\"reason\":\"广告\"}"
            }
        }]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("被回复 user_id=88"))
            .respond_with(sequence(vec![
                serde_json::json!({
                    "choices": [{ "message": { "content": null, "tool_calls": tool_call } }]
                }),
                serde_json::json!({
                    "choices": [{ "message": { "content": "已完成群管操作" } }]
                }),
            ]))
            .expect(2)
            .mount(&server)
            .await;

        let mut agent = AgentConfig {
            backend: AgentProviderConfig {
                name: "default".into(),
                url: server.uri(),
                api_key: "k".into(),
                api_type: "chat_completions".into(),
                priority: 0,
            },
            default_model: "tool-model".into(),
            streaming: false,
            ..AgentConfig::default()
        };
        agent.tools.enabled = true;
        let moderation = RecordingModeration::default();
        let calls = moderation.calls.clone();
        let dispatcher = DefaultLlmInvoker::new(
            OpenAiClient::new(agent.clone()),
            agent,
            PerformanceConfig::default(),
        )
        .with_model_selector(Arc::new(PolicySelector {
            moderation: true,
            web: true,
        }))
        .with_moderation(Arc::new(moderation));
        let mut ctx = sample_ctx();
        ctx.chat_id = -100;
        ctx.user_id = 1_087_968_824;
        // 使用未命中确定性群管词的表达，覆盖模型工具调用路径。
        ctx.message_text = "处理一下这个广告用户".into();
        ctx.reply_to_message_id = Some(77);
        ctx.reply_to_user_id = Some(88);
        ctx.operator_is_anonymous_admin = true;

        let result = dispatcher.invoke(&ctx).await;
        assert_eq!(result.response_text, "已完成群管操作");
        let calls = calls.lock().expect("recording lock");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].chat_id, -100);
        assert_eq!(calls[0].operator_user_id, 1_087_968_824);
        assert!(calls[0].anonymous_admin);
        assert!(calls[0].arguments.contains("\"target_user_id\":88"));
    }
}
