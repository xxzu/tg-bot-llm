use crate::tool_loop::HistoryTurn;
use crate::{
    ModelHealthRegistry, ModelHealthStatus, ModelTarget, ProviderFailure, ProviderRouter,
    ProviderUnavailable,
};
use base64::Engine;
use rmiobot_config::{AgentConfig, AgentProviderConfig};
use serde::Deserialize;
use std::time::Duration;
use thiserror::Error;

pub const LLM_TIMEOUT_MESSAGE: &str = "模型响应超时，请重试或换模型";
pub const LLM_AUTH_MESSAGE: &str = "模型未配置或密钥无效";
pub(crate) const NO_AUTH_API_KEY: &str = "none";

pub(crate) fn apply_provider_auth(
    request: reqwest::RequestBuilder,
    api_key: &str,
) -> reqwest::RequestBuilder {
    if api_key.trim().eq_ignore_ascii_case(NO_AUTH_API_KEY) {
        request
    } else {
        request.bearer_auth(api_key.trim())
    }
}

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("请求超时")]
    Timeout,
    #[error("API 密钥无效")]
    Unauthorized,
    #[error("模型未配置: {0}")]
    NotConfigured(String),
    #[error("解析响应失败: {0}")]
    Parse(String),
    #[error("工具可能已经执行，禁止从头重试: {0}")]
    ToolAfterExecution(String),
    #[error("流式响应在已输出内容后中断: {reason}")]
    StreamInterrupted {
        partial_output: String,
        reason: String,
    },
}

#[derive(Debug, Error)]
pub enum RoutedLlmError {
    #[error(transparent)]
    ProviderUnavailable(#[from] ProviderUnavailable),
    #[error(transparent)]
    Llm(#[from] LlmError),
}

#[derive(Debug, Clone, Default)]
pub struct LlmChatRequest {
    pub model_id: String,
    pub system_prompt: String,
    /// 注入的多轮历史（user/assistant 交替），可为空。
    pub history: Vec<HistoryTurn>,
    pub user_message: String,
    pub timeout_sec: u64,
}

impl LlmChatRequest {
    /// 构建 OpenAI messages 数组：system + history + user。
    pub(crate) fn build_messages(&self) -> Vec<serde_json::Value> {
        let mut messages = vec![serde_json::json!({
            "role": "system",
            "content": self.system_prompt,
        })];
        for turn in &self.history {
            messages.push(serde_json::json!({
                "role": turn.role,
                "content": turn.content,
            }));
        }
        messages.push(serde_json::json!({
            "role": "user",
            "content": self.user_message,
        }));
        messages
    }
}

#[derive(Debug, Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatMessage,
}

#[derive(Debug, Deserialize)]
struct ChatMessage {
    content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TranscriptionResponse {
    text: String,
}

#[derive(Clone)]
pub struct OpenAiClient {
    http: reqwest::Client,
    agent: AgentConfig,
    router: ProviderRouter,
    model_health: ModelHealthRegistry,
}

impl OpenAiClient {
    pub fn new(agent: AgentConfig) -> Self {
        let router = ProviderRouter::new(&agent);
        let model_health = ModelHealthRegistry::new(&agent);
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(120))
                // webfetch 复用此 client；禁止公开 URL 重定向到内网绕过 SSRF 检查。
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("reqwest client"),
            agent,
            router,
            model_health,
        }
    }

    pub fn with_http(agent: AgentConfig, http: reqwest::Client) -> Self {
        let router = ProviderRouter::new(&agent);
        let model_health = ModelHealthRegistry::new(&agent);
        Self {
            http,
            agent,
            router,
            model_health,
        }
    }

    pub fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    pub fn provider_router(&self) -> &ProviderRouter {
        &self.router
    }

    pub fn model_health(&self) -> &ModelHealthRegistry {
        &self.model_health
    }

    pub async fn probe_model(&self, logical_id: &str) -> ModelHealthStatus {
        let Some(target) = self.router.resolve_model(logical_id, &["chat"]) else {
            let error = LlmError::NotConfigured("模型不支持 chat".into());
            self.model_health.record_llm_error(logical_id, &error).await;
            return self.model_health.snapshot(logical_id).await;
        };
        let request = LlmChatRequest {
            model_id: target.upstream_id.clone(),
            system_prompt: "你是健康检查助手。".into(),
            history: Vec::new(),
            user_message: "只回复 OK".into(),
            timeout_sec: 15,
        };
        match self.chat_target(&target, request).await {
            Ok(_) => self.model_health.record_success(logical_id).await,
            Err(RoutedLlmError::Llm(error)) => {
                self.model_health.record_llm_error(logical_id, &error).await
            }
            Err(RoutedLlmError::ProviderUnavailable(error)) => {
                self.model_health
                    .record_provider_unavailable(logical_id, &error)
                    .await
            }
        }
        self.model_health.snapshot(logical_id).await
    }

    pub(crate) fn max_output_tokens(&self) -> u32 {
        self.agent.max_output_tokens.max(1)
    }

    pub fn resolve_provider(&self) -> Result<(&str, &AgentProviderConfig), LlmError> {
        let prov = &self.agent.backend;
        let name = if prov.name.trim().is_empty() {
            "provider"
        } else {
            prov.name.as_str()
        };
        if prov.url.is_empty() || prov.api_key.is_empty() {
            return Err(LlmError::NotConfigured(format!(
                "provider `{name}` 缺少 url 或 api_key"
            )));
        }
        Ok((name, prov))
    }

    pub async fn chat(&self, req: LlmChatRequest) -> Result<String, LlmError> {
        let (_name, prov) = self.resolve_provider()?;
        let url = format!("{}/chat/completions", prov.url.trim_end_matches('/'));
        let body = serde_json::json!({
            "model": req.model_id,
            "messages": req.build_messages(),
            "stream": false,
            "max_tokens": self.agent.max_output_tokens.max(1),
        });

        let fut = apply_provider_auth(self.http.post(&url), &prov.api_key)
            .json(&body)
            .send();

        let response = tokio::time::timeout(Duration::from_secs(req.timeout_sec.max(1)), fut)
            .await
            .map_err(|_| LlmError::Timeout)?
            .map_err(|e| {
                if e.is_timeout() {
                    LlmError::Timeout
                } else {
                    LlmError::Parse(e.to_string())
                }
            })?;

        let status = response.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(LlmError::Unauthorized);
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(LlmError::Http {
                status: status.as_u16(),
                body,
            });
        }

        let parsed: ChatCompletionResponse = response
            .json()
            .await
            .map_err(|e| LlmError::Parse(e.to_string()))?;

        parsed
            .choices
            .first()
            .and_then(|c| c.message.content.clone())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| LlmError::Parse("空响应".into()))
    }

    /// Send a non-streaming OpenAI-compatible request to a concrete routed target.
    ///
    /// This is the migration path for the dispatcher: it acquires a provider lease and records
    /// success/failure (including `Retry-After`) in the shared router. The legacy `chat` method is
    /// retained until all call sites route through `ModelTarget`.
    pub async fn chat_target(
        &self,
        target: &ModelTarget,
        req: LlmChatRequest,
    ) -> Result<String, RoutedLlmError> {
        let lease = self.router.acquire(target).await?;
        let provider = target.provider();
        if provider.url.trim().is_empty() || provider.api_key.trim().is_empty() {
            let error = LlmError::NotConfigured(format!(
                "provider `{}` 缺少 url 或 api_key",
                target.provider_name
            ));
            let _ = self
                .router
                .record_failure(lease, ProviderFailure::ModelOrRequest)
                .await;
            return Err(error.into());
        }
        if provider.api_type != "chat_completions" {
            let error = LlmError::NotConfigured(format!(
                "provider `{}` 暂不支持 api_type={}",
                target.provider_name, provider.api_type
            ));
            let _ = self
                .router
                .record_failure(lease, ProviderFailure::ModelOrRequest)
                .await;
            return Err(error.into());
        }

        let url = format!("{}/chat/completions", provider.url.trim_end_matches('/'));
        let body = serde_json::json!({
            "model": target.upstream_id,
            "messages": req.build_messages(),
            "stream": false,
            "max_tokens": self.agent.max_output_tokens.max(1),
        });
        let request = apply_provider_auth(self.http.post(url), &provider.api_key)
            .json(&body)
            .send();
        let response = match tokio::time::timeout(
            Duration::from_secs(req.timeout_sec.max(1)),
            request,
        )
        .await
        {
            Err(_) => {
                let error = LlmError::Timeout;
                let _ = self
                    .router
                    .record_failure(lease, ProviderFailure::Timeout)
                    .await;
                return Err(error.into());
            }
            Ok(Err(error)) => {
                let failure = if error.is_timeout() {
                    ProviderFailure::Timeout
                } else {
                    ProviderFailure::Transport
                };
                let llm_error = if error.is_timeout() {
                    LlmError::Timeout
                } else {
                    LlmError::Parse(error.to_string())
                };
                let _ = self.router.record_failure(lease, failure).await;
                return Err(llm_error.into());
            }
            Ok(Ok(response)) => response,
        };

        let status = response.status();
        let retry_after = parse_retry_after(response.headers().get(reqwest::header::RETRY_AFTER));
        if status.as_u16() == 401 || status.as_u16() == 403 {
            let _ = self
                .router
                .record_failure(lease, ProviderFailure::Unauthorized)
                .await;
            return Err(LlmError::Unauthorized.into());
        }
        if !status.is_success() {
            let status = status.as_u16();
            let body = response.text().await.unwrap_or_default();
            let failure = if status == 429 {
                ProviderFailure::RateLimited { retry_after }
            } else if (500..=599).contains(&status) {
                ProviderFailure::Server { status }
            } else {
                ProviderFailure::ModelOrRequest
            };
            let _ = self.router.record_failure(lease, failure).await;
            return Err(LlmError::Http { status, body }.into());
        }

        let parsed: ChatCompletionResponse = match response.json().await {
            Ok(parsed) => parsed,
            Err(error) => {
                let _ = self
                    .router
                    .record_failure(lease, ProviderFailure::InvalidResponse)
                    .await;
                return Err(LlmError::Parse(error.to_string()).into());
            }
        };
        let content = parsed
            .choices
            .first()
            .and_then(|choice| choice.message.content.clone())
            .filter(|content| !content.trim().is_empty());
        match content {
            Some(content) => {
                self.router.record_success(lease).await;
                Ok(content)
            }
            None => {
                let _ = self
                    .router
                    .record_failure(lease, ProviderFailure::InvalidResponse)
                    .await;
                Err(LlmError::Parse("空响应".into()).into())
            }
        }
    }

    pub async fn vision(
        &self,
        model_id: &str,
        prompt: &str,
        image: &[u8],
        mime_type: &str,
        timeout_sec: u64,
    ) -> Result<String, LlmError> {
        let (_name, prov) = self.resolve_provider()?;
        let url = format!("{}/chat/completions", prov.url.trim_end_matches('/'));
        let encoded = base64::engine::general_purpose::STANDARD.encode(image);
        let body = serde_json::json!({
            "model": model_id,
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": prompt },
                    {
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{mime_type};base64,{encoded}")
                        }
                    }
                ]
            }],
            "stream": false
        });
        let response = tokio::time::timeout(
            Duration::from_secs(timeout_sec.max(1)),
            apply_provider_auth(self.http.post(url), &prov.api_key)
                .json(&body)
                .send(),
        )
        .await
        .map_err(|_| LlmError::Timeout)?
        .map_err(|error| LlmError::Parse(error.to_string()))?;
        parse_chat_response(response).await
    }

    /// Send a vision request to a concrete routed model and update shared provider health.
    pub async fn vision_target(
        &self,
        target: &ModelTarget,
        prompt: &str,
        image: &[u8],
        mime_type: &str,
        timeout_sec: u64,
    ) -> Result<String, RoutedLlmError> {
        let lease = self.router.acquire(target).await?;
        let provider = target.provider();
        if provider.url.trim().is_empty() || provider.api_key.trim().is_empty() {
            let error = LlmError::NotConfigured(format!(
                "provider `{}` 缺少 url 或 api_key",
                target.provider_name
            ));
            let _ = self
                .router
                .record_failure(lease, ProviderFailure::ModelOrRequest)
                .await;
            return Err(error.into());
        }
        if provider.api_type != "chat_completions" {
            let error = LlmError::NotConfigured(format!(
                "provider `{}` 暂不支持 api_type={}",
                target.provider_name, provider.api_type
            ));
            let _ = self
                .router
                .record_failure(lease, ProviderFailure::ModelOrRequest)
                .await;
            return Err(error.into());
        }

        let url = format!("{}/chat/completions", provider.url.trim_end_matches('/'));
        let encoded = base64::engine::general_purpose::STANDARD.encode(image);
        let body = serde_json::json!({
            "model": target.upstream_id,
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": prompt },
                    {
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{mime_type};base64,{encoded}")
                        }
                    }
                ]
            }],
            "stream": false
        });
        let request = apply_provider_auth(self.http.post(url), &provider.api_key)
            .json(&body)
            .send();
        let response =
            match tokio::time::timeout(Duration::from_secs(timeout_sec.max(1)), request).await {
                Err(_) => {
                    let _ = self
                        .router
                        .record_failure(lease, ProviderFailure::Timeout)
                        .await;
                    return Err(LlmError::Timeout.into());
                }
                Ok(Err(error)) => {
                    let failure = if error.is_timeout() {
                        ProviderFailure::Timeout
                    } else {
                        ProviderFailure::Transport
                    };
                    let llm_error = if error.is_timeout() {
                        LlmError::Timeout
                    } else {
                        LlmError::Parse(error.to_string())
                    };
                    let _ = self.router.record_failure(lease, failure).await;
                    return Err(llm_error.into());
                }
                Ok(Ok(response)) => response,
            };

        let status = response.status();
        let retry_after = parse_retry_after(response.headers().get(reqwest::header::RETRY_AFTER));
        if status.as_u16() == 401 || status.as_u16() == 403 {
            let _ = self
                .router
                .record_failure(lease, ProviderFailure::Unauthorized)
                .await;
            return Err(LlmError::Unauthorized.into());
        }
        if !status.is_success() {
            let status = status.as_u16();
            let body = response.text().await.unwrap_or_default();
            let failure = classify_http_failure(status, retry_after);
            let _ = self.router.record_failure(lease, failure).await;
            return Err(LlmError::Http { status, body }.into());
        }

        let parsed: ChatCompletionResponse = match response.json().await {
            Ok(parsed) => parsed,
            Err(error) => {
                let _ = self
                    .router
                    .record_failure(lease, ProviderFailure::InvalidResponse)
                    .await;
                return Err(LlmError::Parse(error.to_string()).into());
            }
        };
        let content = parsed
            .choices
            .first()
            .and_then(|choice| choice.message.content.clone())
            .filter(|content| !content.trim().is_empty());
        match content {
            Some(content) => {
                self.router.record_success(lease).await;
                Ok(content)
            }
            None => {
                let _ = self
                    .router
                    .record_failure(lease, ProviderFailure::InvalidResponse)
                    .await;
                Err(LlmError::Parse("空响应".into()).into())
            }
        }
    }

    /// Try routed vision targets in order. No user-visible output occurs inside this method, so it
    /// is safe to move to the next provider after a failed attempt.
    pub async fn vision_routed(
        &self,
        targets: &[ModelTarget],
        prompt: &str,
        image: &[u8],
        mime_type: &str,
        timeout_sec: u64,
    ) -> Result<String, RoutedLlmError> {
        let mut last_error = None;
        for target in targets {
            match self
                .vision_target(target, prompt, image, mime_type, timeout_sec)
                .await
            {
                Ok(content) => return Ok(content),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            LlmError::NotConfigured("没有满足 vision 能力要求的模型".into()).into()
        }))
    }

    pub async fn transcribe(
        &self,
        audio: Vec<u8>,
        filename: &str,
        timeout_sec: u64,
    ) -> Result<String, LlmError> {
        let (_name, prov) = self.resolve_provider()?;
        let url = format!("{}/audio/transcriptions", prov.url.trim_end_matches('/'));
        let part = reqwest::multipart::Part::bytes(audio)
            .file_name(filename.to_string())
            .mime_str("audio/ogg")
            .map_err(|error| LlmError::Parse(error.to_string()))?;
        let form = reqwest::multipart::Form::new()
            .text("model", self.agent.transcription_model.clone())
            .part("file", part);
        let response = tokio::time::timeout(
            Duration::from_secs(timeout_sec.max(1)),
            apply_provider_auth(self.http.post(url), &prov.api_key)
                .multipart(form)
                .send(),
        )
        .await
        .map_err(|_| LlmError::Timeout)?
        .map_err(|error| LlmError::Parse(error.to_string()))?;
        let status = response.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(LlmError::Unauthorized);
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(LlmError::Http {
                status: status.as_u16(),
                body,
            });
        }
        let parsed: TranscriptionResponse = response
            .json()
            .await
            .map_err(|error| LlmError::Parse(error.to_string()))?;
        let text = parsed.text.trim().to_string();
        if text.is_empty() {
            Err(LlmError::Parse("语音识别结果为空".into()))
        } else {
            Ok(text)
        }
    }

    /// Send a transcription request to a concrete routed model and update provider health.
    pub async fn transcribe_target(
        &self,
        target: &ModelTarget,
        audio: Vec<u8>,
        filename: &str,
        timeout_sec: u64,
    ) -> Result<String, RoutedLlmError> {
        let lease = self.router.acquire(target).await?;
        let provider = target.provider();
        if provider.url.trim().is_empty() || provider.api_key.trim().is_empty() {
            let error = LlmError::NotConfigured(format!(
                "provider `{}` 缺少 url 或 api_key",
                target.provider_name
            ));
            let _ = self
                .router
                .record_failure(lease, ProviderFailure::ModelOrRequest)
                .await;
            return Err(error.into());
        }

        let part = match reqwest::multipart::Part::bytes(audio)
            .file_name(filename.to_string())
            .mime_str("audio/ogg")
        {
            Ok(part) => part,
            Err(error) => {
                let _ = self
                    .router
                    .record_failure(lease, ProviderFailure::ModelOrRequest)
                    .await;
                return Err(LlmError::Parse(error.to_string()).into());
            }
        };
        let form = reqwest::multipart::Form::new()
            .text("model", target.upstream_id.clone())
            .part("file", part);
        let url = format!(
            "{}/audio/transcriptions",
            provider.url.trim_end_matches('/')
        );
        let request = apply_provider_auth(self.http.post(url), &provider.api_key)
            .multipart(form)
            .send();
        let response =
            match tokio::time::timeout(Duration::from_secs(timeout_sec.max(1)), request).await {
                Err(_) => {
                    let _ = self
                        .router
                        .record_failure(lease, ProviderFailure::Timeout)
                        .await;
                    return Err(LlmError::Timeout.into());
                }
                Ok(Err(error)) => {
                    let failure = if error.is_timeout() {
                        ProviderFailure::Timeout
                    } else {
                        ProviderFailure::Transport
                    };
                    let llm_error = if error.is_timeout() {
                        LlmError::Timeout
                    } else {
                        LlmError::Parse(error.to_string())
                    };
                    let _ = self.router.record_failure(lease, failure).await;
                    return Err(llm_error.into());
                }
                Ok(Ok(response)) => response,
            };

        let status = response.status();
        let retry_after = parse_retry_after(response.headers().get(reqwest::header::RETRY_AFTER));
        if status.as_u16() == 401 || status.as_u16() == 403 {
            let _ = self
                .router
                .record_failure(lease, ProviderFailure::Unauthorized)
                .await;
            return Err(LlmError::Unauthorized.into());
        }
        if !status.is_success() {
            let status = status.as_u16();
            let body = response.text().await.unwrap_or_default();
            let failure = classify_http_failure(status, retry_after);
            let _ = self.router.record_failure(lease, failure).await;
            return Err(LlmError::Http { status, body }.into());
        }

        let parsed: TranscriptionResponse = match response.json().await {
            Ok(parsed) => parsed,
            Err(error) => {
                let _ = self
                    .router
                    .record_failure(lease, ProviderFailure::InvalidResponse)
                    .await;
                return Err(LlmError::Parse(error.to_string()).into());
            }
        };
        let text = parsed.text.trim().to_string();
        if text.is_empty() {
            let _ = self
                .router
                .record_failure(lease, ProviderFailure::InvalidResponse)
                .await;
            Err(LlmError::Parse("语音识别结果为空".into()).into())
        } else {
            self.router.record_success(lease).await;
            Ok(text)
        }
    }

    /// Try routed transcription targets in order before returning a user-visible failure.
    pub async fn transcribe_routed(
        &self,
        targets: &[ModelTarget],
        audio: &[u8],
        filename: &str,
        timeout_sec: u64,
    ) -> Result<String, RoutedLlmError> {
        let mut last_error = None;
        for target in targets {
            match self
                .transcribe_target(target, audio.to_vec(), filename, timeout_sec)
                .await
            {
                Ok(text) => return Ok(text),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            LlmError::NotConfigured("没有满足 transcription 能力要求的模型".into()).into()
        }))
    }

    pub fn user_visible_error(err: &LlmError) -> &'static str {
        match err {
            LlmError::Timeout => LLM_TIMEOUT_MESSAGE,
            LlmError::Unauthorized | LlmError::NotConfigured(_) => LLM_AUTH_MESSAGE,
            _ => "模型暂时不可用，请稍后再试",
        }
    }
}

fn classify_http_failure(status: u16, retry_after: Option<Duration>) -> ProviderFailure {
    if status == 429 {
        ProviderFailure::RateLimited { retry_after }
    } else if (500..=599).contains(&status) {
        ProviderFailure::Server { status }
    } else {
        ProviderFailure::ModelOrRequest
    }
}

pub(crate) fn parse_retry_after(value: Option<&reqwest::header::HeaderValue>) -> Option<Duration> {
    let raw = value?.to_str().ok()?.trim();
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let retry_at = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
    let now = chrono::Utc::now();
    let retry_at = retry_at.with_timezone(&chrono::Utc);
    let seconds = retry_at.signed_duration_since(now).num_seconds();
    Some(Duration::from_secs(seconds.max(0) as u64))
}

async fn parse_chat_response(response: reqwest::Response) -> Result<String, LlmError> {
    let status = response.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(LlmError::Unauthorized);
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(LlmError::Http {
            status: status.as_u16(),
            body,
        });
    }
    let parsed: ChatCompletionResponse = response
        .json()
        .await
        .map_err(|error| LlmError::Parse(error.to_string()))?;
    parsed
        .choices
        .first()
        .and_then(|choice| choice.message.content.clone())
        .filter(|content| !content.trim().is_empty())
        .ok_or_else(|| LlmError::Parse("空响应".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmiobot_config::{AgentModelConfig, AgentProviderConfig};
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_agent(base_url: &str) -> AgentConfig {
        let providers = vec![AgentProviderConfig {
            name: "default".into(),
            url: base_url.into(),
            api_key: "test-key".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        }];
        AgentConfig {
            backend: providers.into_iter().next().expect("provider"),
            default_model: "gpt-4o-mini".into(),
            ..AgentConfig::default()
        }
    }

    fn routed_agent(base_url: &str) -> AgentConfig {
        let mut agent = test_agent(base_url);
        agent.models = vec![AgentModelConfig {
            id: "logical-chat".into(),
            provider: "default".into(),
            upstream_id: "upstream-chat".into(),
            label: "test".into(),
            capabilities: vec!["chat".into()],
        }];
        agent.provider_routing.enabled = true;
        agent
    }

    fn media_routed_agent(primary_url: &str, fallback_url: &str) -> AgentConfig {
        let mut agent = AgentConfig {
            backend: AgentProviderConfig {
                name: "primary".into(),
                url: primary_url.into(),
                api_key: "primary-key".into(),
                api_type: "chat_completions".into(),
                priority: 10,
            },
            providers: vec![AgentProviderConfig {
                name: "fallback".into(),
                url: fallback_url.into(),
                api_key: "fallback-key".into(),
                api_type: "chat_completions".into(),
                priority: 20,
            }],
            models: vec![
                AgentModelConfig {
                    id: "primary-vision".into(),
                    provider: "primary".into(),
                    upstream_id: "primary-vision-upstream".into(),
                    label: "primary vision".into(),
                    capabilities: vec!["vision".into()],
                },
                AgentModelConfig {
                    id: "fallback-vision".into(),
                    provider: "fallback".into(),
                    upstream_id: "fallback-vision-upstream".into(),
                    label: "fallback vision".into(),
                    capabilities: vec!["vision".into()],
                },
                AgentModelConfig {
                    id: "primary-stt".into(),
                    provider: "primary".into(),
                    upstream_id: "primary-stt-upstream".into(),
                    label: "primary stt".into(),
                    capabilities: vec!["transcription".into()],
                },
                AgentModelConfig {
                    id: "fallback-stt".into(),
                    provider: "fallback".into(),
                    upstream_id: "fallback-stt-upstream".into(),
                    label: "fallback stt".into(),
                    capabilities: vec!["transcription".into()],
                },
            ],
            ..AgentConfig::default()
        };
        agent.provider_routing.enabled = true;
        agent.provider_routing.max_provider_attempts = 2;
        agent
    }

    #[tokio::test]
    async fn chat_parses_completion() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "你好！"}}]
            })))
            .mount(&server)
            .await;

        let client = OpenAiClient::new(test_agent(&server.uri()));
        let reply = client
            .chat(LlmChatRequest {
                model_id: "gpt-4o-mini".into(),
                system_prompt: "你是助手".into(),
                user_message: "hi".into(),
                timeout_sec: 5,
                ..Default::default()
            })
            .await
            .expect("chat");
        assert_eq!(reply, "你好！");
    }

    #[tokio::test]
    async fn anonymous_provider_omits_authorization_header() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "匿名成功"}}]
            })))
            .mount(&server)
            .await;

        let mut agent = test_agent(&server.uri());
        agent.backend.api_key = NO_AUTH_API_KEY.into();
        let client = OpenAiClient::new(agent);
        let reply = client
            .chat(LlmChatRequest {
                model_id: "anonymous-model".into(),
                user_message: "hi".into(),
                timeout_sec: 5,
                ..Default::default()
            })
            .await
            .expect("anonymous chat");
        assert_eq!(reply, "匿名成功");
        let requests = server.received_requests().await.expect("record requests");
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].headers.contains_key("authorization"));
    }

    #[tokio::test]
    async fn unauthorized_maps_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;

        let client = OpenAiClient::new(test_agent(&server.uri()));
        let err = client
            .chat(LlmChatRequest {
                model_id: "gpt-4o-mini".into(),
                system_prompt: String::new(),
                user_message: "hi".into(),
                timeout_sec: 5,
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(err, LlmError::Unauthorized));
    }

    #[tokio::test]
    async fn routed_chat_uses_upstream_id_and_records_success() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"model\":\"upstream-chat\""))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "路由成功"}}]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let agent = routed_agent(&server.uri());
        let client = OpenAiClient::new(agent);
        let target = client
            .provider_router()
            .resolve_model("logical-chat", &["chat"])
            .expect("target");
        let result = client
            .chat_target(
                &target,
                LlmChatRequest {
                    model_id: "must-not-be-sent".into(),
                    system_prompt: "sys".into(),
                    user_message: "hi".into(),
                    timeout_sec: 5,
                    ..Default::default()
                },
            )
            .await
            .expect("routed chat");

        assert_eq!(result, "路由成功");
        assert_eq!(
            client.provider_router().health_snapshot("default").await,
            Some(crate::ProviderHealthSnapshot::Healthy)
        );
    }

    #[tokio::test]
    async fn routed_vision_cools_rate_limited_provider_and_uses_other_url() {
        let primary = MockServer::start().await;
        let fallback = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains(
                "\"model\":\"primary-vision-upstream\"",
            ))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "60"))
            .expect(1)
            .mount(&primary)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains(
                "\"model\":\"fallback-vision-upstream\"",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "备用视觉成功"}}]
            })))
            .expect(1)
            .mount(&fallback)
            .await;

        let client = OpenAiClient::new(media_routed_agent(&primary.uri(), &fallback.uri()));
        let targets = client.provider_router().candidates(
            "primary-vision",
            &["fallback-vision".into()],
            &["vision"],
        );
        let result = client
            .vision_routed(&targets, "描述图片", b"jpeg-data", "image/jpeg", 5)
            .await
            .expect("fallback vision");

        assert_eq!(result, "备用视觉成功");
        assert!(matches!(
            client.provider_router().health_snapshot("primary").await,
            Some(crate::ProviderHealthSnapshot::Cooling { .. })
        ));
        assert_eq!(
            client.provider_router().health_snapshot("fallback").await,
            Some(crate::ProviderHealthSnapshot::Healthy)
        );
    }

    #[tokio::test]
    async fn routed_transcription_uses_other_url_after_server_failure() {
        let primary = MockServer::start().await;
        let fallback = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&primary)
            .await;
        Mock::given(method("POST"))
            .and(path("/audio/transcriptions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"text": "备用语音成功"})),
            )
            .expect(1)
            .mount(&fallback)
            .await;

        let client = OpenAiClient::new(media_routed_agent(&primary.uri(), &fallback.uri()));
        let targets = client.provider_router().candidates(
            "primary-stt",
            &["fallback-stt".into()],
            &["transcription"],
        );
        let result = client
            .transcribe_routed(&targets, b"ogg-data", "voice.ogg", 5)
            .await
            .expect("fallback transcription");

        assert_eq!(result, "备用语音成功");
        assert_eq!(
            client.provider_router().health_snapshot("primary").await,
            Some(crate::ProviderHealthSnapshot::Healthy)
        );
        assert_eq!(
            client.provider_router().health_snapshot("fallback").await,
            Some(crate::ProviderHealthSnapshot::Healthy)
        );
    }

    #[test]
    fn retry_after_supports_delta_seconds() {
        let value = reqwest::header::HeaderValue::from_static("47");
        assert_eq!(
            parse_retry_after(Some(&value)),
            Some(Duration::from_secs(47))
        );
    }
}
