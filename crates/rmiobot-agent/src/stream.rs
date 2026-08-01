//! OpenAI 兼容 SSE 流式解析（对标 gemini `utils/stream_reply.py` 的 token 流消费）。
//!
//! 解码器为纯函数 + 状态机，不依赖 Telegram / 网络，便于单测；
//! [`OpenAiClient::chat_stream`] 在其上用 `reqwest::bytes_stream` 做真增量消费。

use crate::client::{
    apply_provider_auth, parse_retry_after, LlmChatRequest, LlmError, OpenAiClient, RoutedLlmError,
};
use crate::{ModelTarget, ProviderFailure};
use futures_util::StreamExt;
use serde::Deserialize;
use std::time::Duration;
use tokio::sync::mpsc;

/// 单个 SSE `data:` 行的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseEvent {
    /// 提取到一个增量 token（可能为空字符串，调用方可忽略空 token）。
    Token(String),
    /// 收到 `[DONE]` 终止标记。
    Done,
    /// 非数据行（注释、空行、无法解析的 JSON）。
    Ignore,
}

#[derive(Debug, Deserialize)]
struct StreamChunk {
    choices: Vec<StreamChoice>,
}

#[derive(Debug, Deserialize)]
struct StreamChoice {
    #[serde(default)]
    delta: StreamDelta,
}

#[derive(Debug, Default, Deserialize)]
struct StreamDelta {
    #[serde(default)]
    content: Option<String>,
}

/// 解析单条 SSE 行（已去除尾部换行）。
pub fn parse_sse_line(line: &str) -> SseEvent {
    let line = line.trim_end_matches('\r');
    let Some(payload) = line.strip_prefix("data:") else {
        return SseEvent::Ignore;
    };
    let payload = payload.trim();
    if payload.is_empty() {
        return SseEvent::Ignore;
    }
    if payload == "[DONE]" {
        return SseEvent::Done;
    }
    match serde_json::from_str::<StreamChunk>(payload) {
        Ok(chunk) => chunk
            .choices
            .into_iter()
            .next()
            .and_then(|c| c.delta.content)
            .map(SseEvent::Token)
            .unwrap_or(SseEvent::Ignore),
        Err(_) => SseEvent::Ignore,
    }
}

/// SSE 字节流解码器：按 `\n` 切分，缓存不完整行，逐行产出事件。
#[derive(Debug, Default)]
pub struct SseDecoder {
    buffer: String,
    done: bool,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    /// 输入一段字节（UTF-8 有损解码），返回新解析出的 token 列表。
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buffer.push_str(&String::from_utf8_lossy(bytes));
        let mut tokens = Vec::new();
        while let Some(idx) = self.buffer.find('\n') {
            let line: String = self.buffer.drain(..=idx).collect();
            match parse_sse_line(line.trim_end_matches('\n')) {
                SseEvent::Token(t) => {
                    if !t.is_empty() {
                        tokens.push(t);
                    }
                }
                SseEvent::Done => {
                    self.done = true;
                    return tokens;
                }
                SseEvent::Ignore => {}
            }
        }
        tokens
    }

    /// 流结束后处理可能残留的最后一行（无换行结尾）。
    pub fn finish(&mut self) -> Vec<String> {
        if self.buffer.trim().is_empty() {
            return Vec::new();
        }
        let line = std::mem::take(&mut self.buffer);
        match parse_sse_line(line.trim_end_matches('\n')) {
            SseEvent::Token(t) if !t.is_empty() => vec![t],
            _ => Vec::new(),
        }
    }
}

impl OpenAiClient {
    /// 真 SSE token 流式补全。每个增量 token 通过 `tx` 发送；返回拼接后的完整文本。
    ///
    /// 若 provider 不支持流或返回非 SSE（解析不出任何 token），则返回 [`LlmError::Parse`]，
    /// 调用方应回退到非流式 [`OpenAiClient::chat`]。
    pub async fn chat_stream(
        &self,
        req: LlmChatRequest,
        tx: mpsc::Sender<String>,
    ) -> Result<String, LlmError> {
        let (_name, prov) = self.resolve_provider()?;
        let url = format!("{}/chat/completions", prov.url.trim_end_matches('/'));
        let body = serde_json::json!({
            "model": req.model_id,
            "messages": req.build_messages(),
            "stream": true,
            "max_tokens": self.max_output_tokens(),
        });

        let fut = apply_provider_auth(self.http_client().post(&url), &prov.api_key)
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

        let mut decoder = SseDecoder::new();
        let mut full = String::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) if full.is_empty() => return Err(LlmError::Parse(error.to_string())),
                Err(error) => {
                    return Err(LlmError::StreamInterrupted {
                        partial_output: full,
                        reason: error.to_string(),
                    });
                }
            };
            for token in decoder.feed(&chunk) {
                full.push_str(&token);
                let _ = tx.send(token).await;
            }
            if decoder.is_done() {
                break;
            }
        }
        for token in decoder.finish() {
            full.push_str(&token);
            let _ = tx.send(token).await;
        }

        let trimmed = full.trim().to_string();
        if trimmed.is_empty() {
            return Err(LlmError::Parse("流式响应为空".into()));
        }
        Ok(trimmed)
    }

    /// Routed streaming equivalent of [`OpenAiClient::chat_stream`].
    ///
    /// It pins the entire response to one concrete target and updates the shared Provider health
    /// state. Callers may try another target only when this returns before any token was emitted;
    /// `StreamInterrupted` always carries partial output and must not be replayed elsewhere.
    pub async fn chat_stream_target(
        &self,
        target: &ModelTarget,
        req: LlmChatRequest,
        tx: mpsc::Sender<String>,
    ) -> Result<String, RoutedLlmError> {
        let timeout = Duration::from_secs(req.timeout_sec.max(1));
        self.chat_stream_target_with_timeouts(target, req, tx, timeout, timeout)
            .await
    }

    /// Routed streaming with independent first-token and token-idle deadlines.
    pub async fn chat_stream_target_with_timeouts(
        &self,
        target: &ModelTarget,
        req: LlmChatRequest,
        tx: mpsc::Sender<String>,
        first_token_timeout: Duration,
        token_idle_timeout: Duration,
    ) -> Result<String, RoutedLlmError> {
        let lease = self.provider_router().acquire(target).await?;
        let provider = target.provider();
        if provider.url.trim().is_empty()
            || provider.api_key.trim().is_empty()
            || provider.api_type != "chat_completions"
        {
            let _ = self
                .provider_router()
                .record_failure(lease, ProviderFailure::ModelOrRequest)
                .await;
            return Err(LlmError::NotConfigured(format!(
                "provider `{}` 未配置 OpenAI Chat Completions",
                target.provider_name
            ))
            .into());
        }
        let url = format!("{}/chat/completions", provider.url.trim_end_matches('/'));
        let body = serde_json::json!({
            "model": target.upstream_id,
            "messages": req.build_messages(),
            "stream": true,
            "max_tokens": self.max_output_tokens(),
        });
        let request = apply_provider_auth(self.http_client().post(url), &provider.api_key)
            .json(&body)
            .send();
        let response = match tokio::time::timeout(
            Duration::from_secs(req.timeout_sec.max(1)),
            request,
        )
        .await
        {
            Err(_) => {
                let _ = self
                    .provider_router()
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
                let _ = self.provider_router().record_failure(lease, failure).await;
                return Err(llm_error.into());
            }
            Ok(Ok(response)) => response,
        };
        let status = response.status();
        let retry_after = parse_retry_after(response.headers().get(reqwest::header::RETRY_AFTER));
        if status.as_u16() == 401 || status.as_u16() == 403 {
            let _ = self
                .provider_router()
                .record_failure(lease, ProviderFailure::Unauthorized)
                .await;
            return Err(LlmError::Unauthorized.into());
        }
        if !status.is_success() {
            let status = status.as_u16();
            let response_body = response.text().await.unwrap_or_default();
            let failure = if status == 429 {
                ProviderFailure::RateLimited { retry_after }
            } else if (500..=599).contains(&status) {
                ProviderFailure::Server { status }
            } else {
                ProviderFailure::ModelOrRequest
            };
            let _ = self.provider_router().record_failure(lease, failure).await;
            return Err(LlmError::Http {
                status,
                body: response_body,
            }
            .into());
        }

        let mut decoder = SseDecoder::new();
        let mut full = String::new();
        let mut stream = response.bytes_stream();
        let first_deadline =
            tokio::time::Instant::now() + first_token_timeout.max(Duration::from_millis(1));
        let idle_timeout = token_idle_timeout.max(Duration::from_millis(1));
        let mut emitted_token = false;
        let mut saw_done = false;
        loop {
            let next = if emitted_token {
                tokio::time::timeout(idle_timeout, stream.next()).await
            } else {
                tokio::time::timeout_at(first_deadline, stream.next()).await
            };
            let item = match next {
                Ok(item) => item,
                Err(_) if full.is_empty() => {
                    let _ = self
                        .provider_router()
                        .record_failure(lease, ProviderFailure::Timeout)
                        .await;
                    return Err(LlmError::Timeout.into());
                }
                Err(_) => {
                    let _ = self
                        .provider_router()
                        .record_failure(lease, ProviderFailure::StreamInterrupted)
                        .await;
                    return Err(LlmError::StreamInterrupted {
                        partial_output: full,
                        reason: "流式响应等待下一个 token 超时".into(),
                    }
                    .into());
                }
            };
            let Some(chunk) = item else {
                break;
            };
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) if full.is_empty() => {
                    let _ = self
                        .provider_router()
                        .record_failure(lease, ProviderFailure::Transport)
                        .await;
                    return Err(LlmError::Parse(error.to_string()).into());
                }
                Err(error) => {
                    let _ = self
                        .provider_router()
                        .record_failure(lease, ProviderFailure::StreamInterrupted)
                        .await;
                    return Err(LlmError::StreamInterrupted {
                        partial_output: full,
                        reason: error.to_string(),
                    }
                    .into());
                }
            };
            let tokens = decoder.feed(&chunk);
            if tokens.iter().any(|token| !token.is_empty()) {
                emitted_token = true;
            }
            for token in tokens {
                full.push_str(&token);
                let _ = tx.send(token).await;
            }
            if decoder.is_done() {
                saw_done = true;
                break;
            }
        }
        for token in decoder.finish() {
            full.push_str(&token);
            let _ = tx.send(token).await;
        }

        if !saw_done {
            let _ = self
                .provider_router()
                .record_failure(
                    lease,
                    if full.is_empty() {
                        ProviderFailure::InvalidResponse
                    } else {
                        ProviderFailure::StreamInterrupted
                    },
                )
                .await;
            if full.is_empty() {
                return Err(LlmError::Parse("SSE 未收到 [DONE] 即结束".into()).into());
            }
            return Err(LlmError::StreamInterrupted {
                partial_output: full,
                reason: "SSE 未收到 [DONE] 即结束".into(),
            }
            .into());
        }

        let trimmed = full.trim().to_string();
        if trimmed.is_empty() {
            let _ = self
                .provider_router()
                .record_failure(lease, ProviderFailure::InvalidResponse)
                .await;
            return Err(LlmError::Parse("流式响应为空".into()).into());
        }
        self.provider_router().record_success(lease).await;
        Ok(trimmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmiobot_config::{AgentConfig, AgentModelConfig, AgentProviderConfig};
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn parse_token_line() {
        let line = r#"data: {"choices":[{"delta":{"content":"你好"}}]}"#;
        assert_eq!(parse_sse_line(line), SseEvent::Token("你好".into()));
    }

    #[test]
    fn parse_done_line() {
        assert_eq!(parse_sse_line("data: [DONE]"), SseEvent::Done);
    }

    #[test]
    fn parse_non_data_ignored() {
        assert_eq!(parse_sse_line(": comment"), SseEvent::Ignore);
        assert_eq!(parse_sse_line(""), SseEvent::Ignore);
        assert_eq!(parse_sse_line("data: not-json"), SseEvent::Ignore);
    }

    #[test]
    fn decoder_handles_split_across_chunks() {
        let mut d = SseDecoder::new();
        // 行被切成两段字节，token 只应在完整行后产出。
        let part1 = b"data: {\"choices\":[{\"delta\":{\"content\":\"Ru";
        let part2 = "st\"}}]}\n".as_bytes();
        assert!(d.feed(part1).is_empty());
        assert_eq!(d.feed(part2), vec!["Rust".to_string()]);
        assert!(!d.is_done());
    }

    #[test]
    fn decoder_accumulates_multiple_tokens_and_done() {
        let mut d = SseDecoder::new();
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\
                    data: {\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\n\
                    data: [DONE]\n";
        let tokens = d.feed(body.as_bytes());
        assert_eq!(tokens, vec!["a".to_string(), "b".to_string()]);
        assert!(d.is_done());
    }

    fn test_agent(base_url: &str) -> AgentConfig {
        let providers = vec![AgentProviderConfig {
            name: "default".into(),
            url: base_url.into(),
            api_key: "k".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        }];
        AgentConfig {
            backend: providers.into_iter().next().expect("provider"),
            default_model: "gpt-4o-mini".into(),
            ..AgentConfig::default()
        }
    }

    #[tokio::test]
    async fn chat_stream_consumes_sse_body() {
        let server = MockServer::start().await;
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"你\"}}]}\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"好\"}}]}\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"！\"}}]}\n\
                   data: [DONE]\n";
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(sse),
            )
            .mount(&server)
            .await;

        let client = OpenAiClient::new(test_agent(&server.uri()));
        let (tx, mut rx) = mpsc::channel(16);
        let handle = tokio::spawn(async move {
            client
                .chat_stream(
                    LlmChatRequest {
                        model_id: "gpt-4o-mini".into(),
                        system_prompt: "sys".into(),
                        user_message: "hi".into(),
                        timeout_sec: 5,
                        ..Default::default()
                    },
                    tx,
                )
                .await
        });

        let mut collected = Vec::new();
        while let Some(tok) = rx.recv().await {
            collected.push(tok);
        }
        let full = handle.await.expect("join").expect("stream");
        assert_eq!(full, "你好！");
        assert_eq!(collected, vec!["你", "好", "！"]);
    }

    #[tokio::test]
    async fn chat_stream_empty_errors_for_fallback() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n"))
            .mount(&server)
            .await;

        let client = OpenAiClient::new(test_agent(&server.uri()));
        let (tx, _rx) = mpsc::channel(4);
        let err = client
            .chat_stream(
                LlmChatRequest {
                    model_id: "m".into(),
                    system_prompt: "s".into(),
                    user_message: "u".into(),
                    timeout_sec: 5,
                    ..Default::default()
                },
                tx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, LlmError::Parse(_)));
    }

    #[tokio::test]
    async fn routed_stream_uses_concrete_upstream_target() {
        let server = MockServer::start().await;
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"备用\"}}]}\n\
                   data: [DONE]\n";
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"model\":\"upstream-stream\""))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(sse),
            )
            .expect(1)
            .mount(&server)
            .await;
        let mut agent = test_agent(&server.uri());
        agent.models = vec![AgentModelConfig {
            id: "logical-stream".into(),
            provider: "default".into(),
            upstream_id: "upstream-stream".into(),
            label: "stream".into(),
            capabilities: vec!["chat".into(), "stream".into()],
        }];
        let client = OpenAiClient::new(agent);
        let target = client
            .provider_router()
            .resolve_model("logical-stream", &["chat", "stream"])
            .expect("target");
        let (tx, mut rx) = mpsc::channel(4);
        let result = client
            .chat_stream_target(
                &target,
                LlmChatRequest {
                    model_id: "ignored".into(),
                    system_prompt: "sys".into(),
                    user_message: "hi".into(),
                    timeout_sec: 5,
                    ..Default::default()
                },
                tx,
            )
            .await
            .expect("routed stream");
        assert_eq!(result, "备用");
        assert_eq!(rx.recv().await.as_deref(), Some("备用"));
    }

    #[tokio::test]
    async fn routed_stream_preserves_partial_output_without_done_marker() {
        let server = MockServer::start().await;
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"半截回复\"}}]}\n";
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(sse),
            )
            .mount(&server)
            .await;
        let mut agent = test_agent(&server.uri());
        agent.models = vec![AgentModelConfig {
            id: "logical-stream".into(),
            provider: "default".into(),
            upstream_id: "upstream-stream".into(),
            label: "stream".into(),
            capabilities: vec!["chat".into(), "stream".into()],
        }];
        let client = OpenAiClient::new(agent);
        let target = client
            .provider_router()
            .resolve_model("logical-stream", &["chat", "stream"])
            .expect("target");
        let (tx, _rx) = mpsc::channel(4);
        let error = client
            .chat_stream_target(
                &target,
                LlmChatRequest {
                    system_prompt: "sys".into(),
                    user_message: "hi".into(),
                    timeout_sec: 5,
                    ..Default::default()
                },
                tx,
            )
            .await
            .expect_err("missing DONE must fail");
        assert!(matches!(
            error,
            RoutedLlmError::Llm(LlmError::StreamInterrupted {
                partial_output,
                ..
            }) if partial_output == "半截回复"
        ));
    }
}
