use crate::client::{LlmChatRequest, LlmError, OpenAiClient, RoutedLlmError};
use crate::cue::CueProvider;
use crate::dispatcher::DefaultLlmInvoker;
use crate::history::HistoryProvider;
use crate::model_health::ModelHealthStatus;
use crate::model_selection::ModelSelector;
use crate::provider_router::{ModelTarget, ProviderHealthSnapshot};
use crate::tools::{ModerationRuntime, StickerRuntime};
use crate::PersonalMemoryProvider;
use rmiobot_config::{AgentConfig, PerformanceConfig};
use rmiobot_pipeline::LlmInvoker;
use std::collections::HashMap;
use std::sync::Arc;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum InvocationError {
    #[error("模型响应超时")]
    Timeout,
    #[error("模型未配置或密钥无效")]
    Unauthorized,
    #[error("模型服务不可用: {0}")]
    Unavailable(String),
    #[error("模型响应无效: {0}")]
    InvalidResponse(String),
}

impl From<LlmError> for InvocationError {
    fn from(error: LlmError) -> Self {
        match error {
            LlmError::Timeout => Self::Timeout,
            LlmError::Unauthorized => Self::Unauthorized,
            LlmError::NotConfigured(reason)
            | LlmError::Unavailable(reason)
            | LlmError::ToolAfterExecution(reason)
            | LlmError::StreamInterrupted { reason, .. } => Self::Unavailable(reason),
            LlmError::Http { status, .. } => Self::Unavailable(format!("HTTP {status}")),
            LlmError::Parse(reason) => Self::InvalidResponse(reason),
        }
    }
}

impl From<RoutedLlmError> for InvocationError {
    fn from(error: RoutedLlmError) -> Self {
        match error {
            RoutedLlmError::Llm(error) => error.into(),
            RoutedLlmError::ProviderUnavailable(error) => Self::Unavailable(error.to_string()),
        }
    }
}

/// Application-facing LLM facade.
///
/// Callers express an invocation intent and never resolve logical models, providers, upstream
/// model IDs, fallbacks or transport details themselves. Vision is the only model-specific
/// feature; chat, streaming and tools are part of the common chat-model contract.
#[derive(Clone)]
pub struct LlmRuntime {
    pub(crate) client: OpenAiClient,
    pub(crate) agent: AgentConfig,
    models: Arc<dyn ModelSelector>,
}

impl LlmRuntime {
    pub fn new(agent: AgentConfig, models: Arc<dyn ModelSelector>) -> Self {
        Self {
            client: OpenAiClient::new(agent.clone()),
            agent,
            models,
        }
    }

    pub fn build_chat_invoker(
        &self,
        perf: PerformanceConfig,
        history: Arc<dyn HistoryProvider>,
        personal_memory: Arc<dyn PersonalMemoryProvider>,
        moderation: Arc<dyn ModerationRuntime>,
        stickers: Option<Arc<dyn StickerRuntime>>,
        cues: Option<Arc<dyn CueProvider>>,
    ) -> Arc<dyn LlmInvoker> {
        let mut invoker = DefaultLlmInvoker::new(self.client.clone(), self.agent.clone(), perf)
            .with_history(history)
            .with_personal_memory(personal_memory)
            .with_model_selector(Arc::clone(&self.models))
            .with_moderation(moderation);
        if let Some(stickers) = stickers {
            invoker = invoker.with_stickers(stickers);
        }
        if let Some(cues) = cues {
            invoker = invoker.with_cues(cues);
        }
        Arc::new(invoker)
    }

    pub(crate) async fn selected_model(&self, chat_id: i64) -> String {
        self.models
            .selected_model(chat_id)
            .await
            .filter(|selected| self.agent.models.iter().any(|model| model.id == *selected))
            .unwrap_or_else(|| self.agent.default_model.clone())
    }

    fn vision_targets_for(&self, selected_model: Option<&str>) -> Vec<ModelTarget> {
        let configured = self.agent.vision_model.trim();
        let primary = if !configured.is_empty() {
            Some(configured)
        } else {
            selected_model.and_then(|selected| {
                self.agent
                    .models
                    .iter()
                    .find(|model| model.id == selected && model.vision)
                    .map(|model| model.id.as_str())
            })
        }
        .or_else(|| {
            self.agent
                .models
                .iter()
                .find(|model| model.vision)
                .map(|model| model.id.as_str())
        });
        let Some(primary) = primary else {
            return Vec::new();
        };
        let fallbacks = self
            .agent
            .models
            .iter()
            .filter(|model| model.vision && model.id != primary)
            .map(|model| model.id.clone())
            .collect::<Vec<_>>();
        self.client
            .provider_router()
            .vision_candidates(primary, &fallbacks)
    }

    pub async fn vision(
        &self,
        chat_id: Option<i64>,
        prompt: &str,
        image: &[u8],
        mime_type: &str,
        timeout_sec: u64,
    ) -> Result<String, InvocationError> {
        let selected = match chat_id {
            Some(chat_id) => Some(self.selected_model(chat_id).await),
            None => None,
        };
        let targets = self.vision_targets_for(selected.as_deref());
        self.client
            .vision_routed(&targets, prompt, image, mime_type, timeout_sec)
            .await
            .map_err(Into::into)
    }

    pub async fn transcribe(
        &self,
        audio: Vec<u8>,
        filename: &str,
        timeout_sec: u64,
    ) -> Result<String, InvocationError> {
        self.client
            .transcribe(audio, filename, timeout_sec)
            .await
            .map_err(Into::into)
    }

    /// 一次性轻量补全：不注入群历史、不写会话轮次、不注册 follow-up、不经过工具循环。
    ///
    /// 供「主动搭话」这类旁路场景使用：调用方自己拼 prompt，本方法只负责选模型、
    /// 走 provider 路由（含失败转移与健康记录）并在超时后放弃。
    pub async fn chat_once(
        &self,
        chat_id: i64,
        system_prompt: &str,
        user_message: &str,
        timeout_sec: u64,
    ) -> Result<String, String> {
        let selected = self.selected_model(chat_id).await;
        let targets = self
            .client
            .provider_router()
            .candidates(&selected, &self.agent.fallback_models);
        let request = LlmChatRequest {
            system_prompt: system_prompt.to_string(),
            history: Vec::new(),
            user_message: user_message.to_string(),
            timeout_sec: timeout_sec.max(1),
        };
        let mut last_error = None;
        for target in targets {
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(timeout_sec.max(1)),
                self.client.chat_target(&target, request.clone()),
            )
            .await;
            match result {
                Ok(Ok(text)) => return Ok(text),
                Ok(Err(error)) => last_error = Some(error.to_string()),
                Err(_) => last_error = Some("一次性补全超时".to_string()),
            }
        }
        Err(last_error.unwrap_or_else(|| "没有可用的对话模型".to_string()))
    }

    pub async fn provider_health_snapshots(&self) -> Vec<(String, u32, ProviderHealthSnapshot)> {
        self.client.provider_router().health_snapshots().await
    }

    pub async fn claim_models_due_for_probe(&self, model_ids: &[String]) -> Vec<String> {
        self.client.model_health().claim_due(model_ids).await
    }

    pub async fn model_health_snapshots(
        &self,
        model_ids: &[String],
    ) -> HashMap<String, ModelHealthStatus> {
        self.client.model_health().snapshots(model_ids).await
    }

    pub async fn probe_model(&self, logical_id: &str) -> ModelHealthStatus {
        self.client.probe_model(logical_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use rmiobot_config::{AgentModelConfig, AgentProviderConfig};

    struct StaticSelector(&'static str);

    #[async_trait]
    impl ModelSelector for StaticSelector {
        async fn selected_model(&self, _chat_id: i64) -> Option<String> {
            Some(self.0.to_string())
        }
    }

    fn runtime(selected: &'static str, vision_model: &str) -> LlmRuntime {
        let provider = AgentProviderConfig {
            name: "provider".into(),
            url: "https://example.com/v1".into(),
            api_key: "test-key".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        };
        let agent = AgentConfig {
            backend: provider,
            default_model: "text".into(),
            vision_model: vision_model.into(),
            models: vec![
                AgentModelConfig {
                    id: "text".into(),
                    provider: "provider".into(),
                    upstream_id: "text-upstream".into(),
                    label: "Text".into(),
                    vision: false,
                },
                AgentModelConfig {
                    id: "vision-a".into(),
                    provider: "provider".into(),
                    upstream_id: "vision-a-upstream".into(),
                    label: "Vision A".into(),
                    vision: true,
                },
                AgentModelConfig {
                    id: "vision-b".into(),
                    provider: "provider".into(),
                    upstream_id: "vision-b-upstream".into(),
                    label: "Vision B".into(),
                    vision: true,
                },
            ],
            ..AgentConfig::default()
        };
        LlmRuntime::new(agent, Arc::new(StaticSelector(selected)))
    }

    #[tokio::test]
    async fn selected_vision_model_is_used_without_exposing_it_to_handler() {
        let runtime = runtime("vision-b", "");
        let selected = runtime.selected_model(42).await;
        let targets = runtime.vision_targets_for(Some(&selected));
        assert_eq!(targets[0].logical_id, "vision-b");
        assert!(targets.iter().all(ModelTarget::supports_vision));
    }

    #[tokio::test]
    async fn configured_vision_model_overrides_non_vision_chat_selection() {
        let runtime = runtime("text", "vision-b");
        let selected = runtime.selected_model(42).await;
        let targets = runtime.vision_targets_for(Some(&selected));
        assert_eq!(targets[0].logical_id, "vision-b");
    }
}
