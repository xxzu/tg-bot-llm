use crate::client::apply_provider_auth;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// 工具循环内置的默认输出上限；生产路径一律使用 `ToolLoopRequest::max_output_tokens`
/// （来自 `agent.max_output_tokens`），此处仅供测试构造使用。
#[cfg(test)]
const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 2048;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON-Schema 形式的参数定义；None 时回退为空对象。
    #[serde(default)]
    pub parameters: Option<Value>,
}

impl ToolSpec {
    pub fn new(name: &str, description: &str) -> Self {
        Self {
            name: name.to_string(),
            description: description.to_string(),
            parameters: None,
        }
    }

    pub fn with_parameters(name: &str, description: &str, parameters: Value) -> Self {
        Self {
            name: name.to_string(),
            description: description.to_string(),
            parameters: Some(parameters),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Error)]
pub enum ToolLoopError {
    #[error("HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("请求超时")]
    Timeout,
    #[error("等待首个流式 token 超时")]
    FirstTokenTimeout,
    #[error("流式 token 空闲超时")]
    TokenIdleTimeout,
    #[error("流式响应中断: {reason}")]
    Partial {
        partial_output: String,
        reason: String,
    },
    #[error("工具结果可直接返回，但模型后续响应失败: {reason}")]
    SafeToolOutput { output: String, reason: String },
    #[error("解析失败: {0}")]
    Parse(String),
    /// 工具执行可能已经产生副作用，禁止调用方从原始用户请求重新开始。
    ///
    /// 这里同时保守覆盖 executor 自身返回错误的情况：executor 可能已经完成外部
    /// 操作、但在组装结果时失败，因此不能假定它没有副作用。
    #[error("工具执行失败: {0}")]
    Tool(String),
}

impl ToolLoopError {
    /// 当前错误是否允许调用方从原始请求重新运行整个工具循环。
    ///
    /// HTTP、超时和解析错误仅在尚未成功执行任何工具时可安全重试。工具循环会在
    /// 首个工具成功后，将后续尚未输出内容的错误转换为 `Tool`；已经发送内容的
    /// 中断则返回 `Partial`，两者都禁止重放。
    pub fn is_retry_safe(&self) -> bool {
        !matches!(
            self,
            Self::Tool(_) | Self::Partial { .. } | Self::SafeToolOutput { .. }
        )
    }

    fn after_tool_execution(self) -> Self {
        match self {
            Self::Tool(_) | Self::Partial { .. } | Self::SafeToolOutput { .. } => self,
            error => Self::Tool(format!("工具已执行，禁止从头重试；后续错误：{error}")),
        }
    }
}

pub type ToolExecutor = Box<
    dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, Serialize)]
struct ChatMessage {
    role: String,
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<ApiToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ApiToolCall {
    id: String,
    #[serde(rename = "type")]
    call_type: String,
    function: ApiFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ApiFunction {
    name: String,
    arguments: String,
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ApiAssistantMessage,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiAssistantMessage {
    content: Option<String>,
    tool_calls: Option<Vec<ApiToolCall>>,
}

fn build_tools_payload(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|t| {
            let params = t.parameters.clone().unwrap_or_else(|| {
                serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": true
                })
            });
            serde_json::json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": params
                }
            })
        })
        .collect()
}

fn tool_call_limit(tool_name: &str) -> u32 {
    match tool_name {
        "weather" | "newssearch" | "send_sticker" => 1,
        "websearch" => 2,
        _ => u32::MAX,
    }
}

fn limited_tool_output(tool_name: &str, limit: u32) -> String {
    format!("本轮 {tool_name} 已达到 {limit} 次调用上限。请根据已有工具结果回答，不要继续搜索。")
}

/// 只读工具失败不会产生外部副作用，可以把错误作为 tool result 交还模型，
/// 让模型改用已有结果、换来源或向用户准确说明失败原因。
fn is_read_only_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "ping"
            | "current_time"
            | "webfetch"
            | "newssearch"
            | "websearch"
            | "weather"
            | "search_group_history"
            | "resolve_group_member"
    )
}

fn failed_tool_output(tool_name: &str, error: &str) -> String {
    format!(
        "工具 {tool_name} 执行失败：{error}。请不要编造结果；可根据已有工具结果回答、改用其他只读来源，或向用户简要说明失败原因。"
    )
}

/// 一条历史消息（user / assistant 交替），用于多轮上下文注入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryTurn {
    pub role: String,
    pub content: String,
}

/// 工具循环请求参数（聚合以满足 clippy 参数上限并便于扩展）。
pub struct ToolLoopRequest<'a> {
    pub url: &'a str,
    pub api_key: &'a str,
    pub model: &'a str,
    pub system_prompt: &'a str,
    pub history: &'a [HistoryTurn],
    pub user_message: &'a str,
    pub tools: &'a [ToolSpec],
    pub max_rounds: u32,
    pub timeout_sec: u64,
    /// 单次生成的最大 token 数(来自 agent.max_output_tokens)。
    pub max_output_tokens: u32,
    /// 采样温度；None 表示不发送，沿用上游默认。
    pub temperature: Option<f32>,
}

/// 工具循环 SSE 阶段的超时设置。
///
/// HTTP 建连与响应头仍由 [`ToolLoopRequest::timeout_sec`] 控制；这里分别限制
/// 响应头之后等待首个语义增量、以及相邻增量之间的等待时间。
#[derive(Debug, Clone, Copy)]
pub struct ToolStreamTimeouts {
    pub first_token: Duration,
    pub after_tool_first_token: Duration,
    pub token_idle: Duration,
}

impl ToolStreamTimeouts {
    pub fn new(first_token: Duration, token_idle: Duration) -> Self {
        Self {
            first_token,
            after_tool_first_token: first_token,
            token_idle,
        }
    }

    pub fn with_after_tool_first_token(mut self, timeout: Duration) -> Self {
        self.after_tool_first_token = timeout;
        self
    }
}

impl Default for ToolStreamTimeouts {
    fn default() -> Self {
        Self {
            first_token: Duration::from_secs(20),
            after_tool_first_token: Duration::from_secs(40),
            token_idle: Duration::from_secs(20),
        }
    }
}

/// 多轮 tools 循环（对标 gemini `complete_with_tools`）。
pub async fn run_tool_loop(
    http: &reqwest::Client,
    req: &ToolLoopRequest<'_>,
    executor: &ToolExecutor,
) -> Result<String, ToolLoopError> {
    let mut messages = vec![ChatMessage {
        role: "system".into(),
        content: Some(req.system_prompt.to_string()),
        tool_calls: None,
        tool_call_id: None,
    }];
    for turn in req.history {
        messages.push(ChatMessage {
            role: turn.role.clone(),
            content: Some(turn.content.clone()),
            tool_calls: None,
            tool_call_id: None,
        });
    }
    messages.push(ChatMessage {
        role: "user".into(),
        content: Some(req.user_message.to_string()),
        tool_calls: None,
        tool_call_id: None,
    });

    let tools_payload = build_tools_payload(req.tools);
    let tool_rounds = req.max_rounds.max(1);
    let total_rounds = tool_rounds.saturating_add(1);
    let url = req.url;
    let api_key = req.api_key;
    let model = req.model;
    let timeout_sec = req.timeout_sec;
    let mut tool_executed = false;
    let mut tool_call_counts = BTreeMap::<String, u32>::new();

    for round_i in 0..total_rounds {
        let finalization_round = round_i == tool_rounds;
        if finalization_round {
            messages.push(ChatMessage {
                role: "user".into(),
                content: Some(
                    "工具调用阶段已结束。禁止继续输出或请求任何工具调用；请仅根据已有工具结果直接给出最终中文答复。"
                        .into(),
                ),
                tool_calls: None,
                tool_call_id: None,
            });
        }
        let mut body = serde_json::json!({
            "model": model,
            "messages": messages,
            "stream": false,
            "max_tokens": req.max_output_tokens,
        });
        if let Some(temp) = req.temperature {
            body["temperature"] = serde_json::json!(temp);
        }
        if !finalization_round {
            body["tools"] = Value::Array(tools_payload.clone());
            body["tool_choice"] = Value::String("auto".into());
        }

        let fut = apply_provider_auth(http.post(url), api_key)
            .json(&body)
            .send();

        let response = tokio::time::timeout(Duration::from_secs(timeout_sec.max(1)), fut)
            .await
            .map_err(|_| {
                let error = ToolLoopError::Timeout;
                if tool_executed {
                    error.after_tool_execution()
                } else {
                    error
                }
            })?
            .map_err(|e| {
                let error = ToolLoopError::Parse(e.to_string());
                if tool_executed {
                    error.after_tool_execution()
                } else {
                    error
                }
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let error = ToolLoopError::Http {
                status: status.as_u16(),
                body,
            };
            return Err(if tool_executed {
                error.after_tool_execution()
            } else {
                error
            });
        }

        let parsed: ChatResponse = response.json().await.map_err(|e| {
            let error = ToolLoopError::Parse(e.to_string());
            if tool_executed {
                error.after_tool_execution()
            } else {
                error
            }
        })?;

        let msg = parsed
            .choices
            .first()
            .map(|c| c.message.clone())
            .ok_or_else(|| {
                let error = ToolLoopError::Parse("空 choices".into());
                if tool_executed {
                    error.after_tool_execution()
                } else {
                    error
                }
            })?;

        let legacy_tool_call =
            msg.content
                .as_deref()
                .and_then(parse_legacy_tool_use)
                .map(|(name, arguments)| ApiToolCall {
                    id: format!("legacy_tool_{round_i}"),
                    call_type: "function".into(),
                    function: ApiFunction { name, arguments },
                });
        if let Some(tool_calls) = msg
            .tool_calls
            .clone()
            .or_else(|| legacy_tool_call.map(|call| vec![call]))
        {
            if finalization_round {
                return Err(ToolLoopError::Tool(
                    "最终总结轮仍返回工具调用，已拒绝继续执行".into(),
                ));
            }
            messages.push(ChatMessage {
                role: "assistant".into(),
                content: msg.content.clone(),
                tool_calls: Some(tool_calls.clone()),
                tool_call_id: None,
            });
            for tc in tool_calls {
                let tool_name = tc.function.name.clone();
                let limit = tool_call_limit(&tool_name);
                let count = tool_call_counts.entry(tool_name.clone()).or_default();
                if *count >= limit {
                    messages.push(ChatMessage {
                        role: "tool".into(),
                        content: Some(limited_tool_output(&tool_name, limit)),
                        tool_calls: None,
                        tool_call_id: Some(tc.id),
                    });
                    continue;
                }
                *count += 1;
                let started = Instant::now();
                let execution = executor(tool_name.clone(), tc.function.arguments.clone()).await;
                match &execution {
                    Ok(output) => info!(
                        model = %req.model,
                        %tool_name,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        output_chars = output.chars().count(),
                        "Agent 工具执行成功"
                    ),
                    Err(error) => warn!(
                        model = %req.model,
                        %tool_name,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        %error,
                        "Agent 工具执行失败"
                    ),
                }
                let out = match execution {
                    Ok(output) => {
                        tool_executed = true;
                        output
                    }
                    Err(error) if is_read_only_tool(&tool_name) => {
                        failed_tool_output(&tool_name, &error)
                    }
                    Err(error) => return Err(ToolLoopError::Tool(error)),
                };
                messages.push(ChatMessage {
                    role: "tool".into(),
                    content: Some(out),
                    tool_calls: None,
                    tool_call_id: Some(tc.id),
                });
            }
            continue;
        }

        if let Some(content) = msg.content.filter(|s| !s.trim().is_empty()) {
            return Ok(content.trim().to_string());
        }

        if round_i == total_rounds - 1 {
            break;
        }
        messages.push(ChatMessage {
            role: "user".into(),
            content: Some("请用简短中文回复用户；若已执法完毕请说明结果。".into()),
            tool_calls: None,
            tool_call_id: None,
        });
    }

    if tool_executed {
        Err(ToolLoopError::Tool(
            "工具已执行，但模型未生成最终回复；禁止从头重试".into(),
        ))
    } else {
        Ok(String::new())
    }
}

#[derive(Debug, Default, Deserialize)]
struct StreamDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<StreamToolCallDelta>,
}

#[derive(Debug, Deserialize)]
struct StreamChunk {
    #[serde(default)]
    choices: Vec<StreamChoice>,
}

#[derive(Debug, Deserialize)]
struct StreamChoice {
    #[serde(default)]
    delta: StreamDelta,
}

#[derive(Debug, Deserialize)]
struct StreamToolCallDelta {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<StreamFunctionDelta>,
}

#[derive(Debug, Deserialize)]
struct StreamFunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug)]
enum ToolSseEvent {
    Delta(StreamDelta),
    Done,
}

#[derive(Debug, Default)]
struct ToolSseDecoder {
    buffer: String,
}

impl ToolSseDecoder {
    fn feed(&mut self, bytes: &[u8]) -> Result<Vec<ToolSseEvent>, ToolLoopError> {
        self.buffer.push_str(&String::from_utf8_lossy(bytes));
        let mut events = Vec::new();
        while let Some(idx) = self.buffer.find('\n') {
            let line: String = self.buffer.drain(..=idx).collect();
            if let Some(event) = parse_tool_sse_line(line.trim_end_matches(['\r', '\n']))? {
                events.push(event);
            }
        }
        Ok(events)
    }

    fn finish(&mut self) -> Result<Vec<ToolSseEvent>, ToolLoopError> {
        if self.buffer.trim().is_empty() {
            return Ok(Vec::new());
        }
        let line = std::mem::take(&mut self.buffer);
        Ok(parse_tool_sse_line(line.trim_end_matches(['\r', '\n']))?
            .into_iter()
            .collect())
    }
}

fn parse_tool_sse_line(line: &str) -> Result<Option<ToolSseEvent>, ToolLoopError> {
    let Some(payload) = line.strip_prefix("data:") else {
        return Ok(None);
    };
    let payload = payload.trim();
    if payload.is_empty() {
        return Ok(None);
    }
    if payload == "[DONE]" {
        return Ok(Some(ToolSseEvent::Done));
    }
    let chunk: StreamChunk =
        serde_json::from_str(payload).map_err(|error| ToolLoopError::Parse(error.to_string()))?;
    Ok(chunk
        .choices
        .into_iter()
        .next()
        .map(|choice| ToolSseEvent::Delta(choice.delta)))
}

#[derive(Debug, Default)]
struct StreamToolCallAccumulator {
    id: String,
    name: String,
    arguments: String,
}

impl StreamToolCallAccumulator {
    fn apply(&mut self, delta: StreamToolCallDelta) {
        if let Some(id) = delta.id {
            // 部分兼容端点会在每个分片重复完整 id；不应拼成 call_1call_1。
            if self.id.is_empty() {
                self.id = id;
            }
        }
        if let Some(function) = delta.function {
            if let Some(name) = function.name {
                self.name.push_str(&name);
            }
            if let Some(arguments) = function.arguments {
                self.arguments.push_str(&arguments);
            }
        }
    }

    fn into_api_call(self, round: u32, index: usize) -> Result<ApiToolCall, ToolLoopError> {
        if self.name.trim().is_empty() {
            return Err(ToolLoopError::Parse(format!(
                "第 {index} 个流式工具调用缺少 function.name"
            )));
        }
        Ok(ApiToolCall {
            id: if self.id.trim().is_empty() {
                format!("stream_tool_{round}_{index}")
            } else {
                self.id
            },
            call_type: "function".into(),
            function: ApiFunction {
                name: self.name,
                arguments: if self.arguments.trim().is_empty() {
                    "{}".into()
                } else {
                    self.arguments
                },
            },
        })
    }
}

#[derive(Debug)]
struct StreamRound {
    content: String,
    tool_calls: Vec<ApiToolCall>,
}

fn nonzero_timeout(duration: Duration) -> Duration {
    if duration.is_zero() {
        Duration::from_millis(1)
    } else {
        duration
    }
}

fn stream_failure(
    error: ToolLoopError,
    visible_output: &str,
    tool_executed: bool,
) -> ToolLoopError {
    if !visible_output.is_empty() {
        let reason = error.to_string();
        ToolLoopError::Partial {
            partial_output: visible_output.to_string(),
            reason,
        }
    } else if tool_executed {
        error.after_tool_execution()
    } else {
        error
    }
}

fn recover_safe_tool_output(
    error: ToolLoopError,
    visible_output: &str,
    safe_tool_output: &Option<String>,
) -> ToolLoopError {
    if visible_output.is_empty() {
        if let Some(output) = safe_tool_output
            .as_ref()
            .filter(|output| !output.trim().is_empty())
        {
            return ToolLoopError::SafeToolOutput {
                output: output.clone(),
                reason: error.to_string(),
            };
        }
    }
    error
}

fn supports_direct_tool_fallback(tool_name: &str) -> bool {
    matches!(tool_name, "current_time" | "weather")
}

fn looks_like_legacy_tool_prefix(content: &str) -> bool {
    let trimmed = content.trim_start();
    if trimmed.is_empty() {
        return true;
    }
    ["<tool_use>", "<tool_call>", "<tool_calls:"]
        .iter()
        .any(|marker| marker.starts_with(trimmed) || trimmed.starts_with(marker))
        || trimmed.starts_with("<tool_call:")
}

async fn forward_safe_content(
    fragment: &str,
    content: &mut String,
    forwarded_len: &mut usize,
    visible_output: &mut String,
    tx: &mpsc::Sender<String>,
) {
    content.push_str(fragment);
    if *forwarded_len == 0 && looks_like_legacy_tool_prefix(content) {
        return;
    }
    let pending = content[*forwarded_len..].to_string();
    *forwarded_len = content.len();
    visible_output.push_str(&pending);
    let _ = tx.send(pending).await;
}

async fn consume_stream_round(
    response: reqwest::Response,
    tx: &mpsc::Sender<String>,
    timeouts: ToolStreamTimeouts,
    visible_output: &mut String,
    tool_executed: bool,
    round: u32,
) -> Result<StreamRound, ToolLoopError> {
    let mut decoder = ToolSseDecoder::default();
    let mut stream = response.bytes_stream();
    let mut content = String::new();
    let mut forwarded_len = 0;
    let mut tool_calls = BTreeMap::<usize, StreamToolCallAccumulator>::new();
    let mut saw_semantic_delta = false;
    let mut done = false;
    let first_token_timeout = if tool_executed {
        timeouts.after_tool_first_token
    } else {
        timeouts.first_token
    };
    let mut deadline = tokio::time::Instant::now() + nonzero_timeout(first_token_timeout);

    while !done {
        let timeout = deadline.saturating_duration_since(tokio::time::Instant::now());
        let next = tokio::time::timeout(timeout, stream.next())
            .await
            .map_err(|_| {
                let error = if saw_semantic_delta {
                    ToolLoopError::TokenIdleTimeout
                } else {
                    ToolLoopError::FirstTokenTimeout
                };
                stream_failure(error, visible_output, tool_executed)
            })?;
        let Some(chunk) = next else {
            break;
        };
        let chunk = chunk.map_err(|error| {
            stream_failure(
                ToolLoopError::Parse(error.to_string()),
                visible_output,
                tool_executed,
            )
        })?;
        let events = decoder
            .feed(&chunk)
            .map_err(|error| stream_failure(error, visible_output, tool_executed))?;
        for event in events {
            match event {
                ToolSseEvent::Done => {
                    done = true;
                    break;
                }
                ToolSseEvent::Delta(delta) => {
                    let mut semantic_delta = false;
                    if let Some(fragment) = delta.content.filter(|value| !value.is_empty()) {
                        semantic_delta = true;
                        forward_safe_content(
                            &fragment,
                            &mut content,
                            &mut forwarded_len,
                            visible_output,
                            tx,
                        )
                        .await;
                    }
                    for tool_delta in delta.tool_calls {
                        semantic_delta = true;
                        tool_calls
                            .entry(tool_delta.index)
                            .or_default()
                            .apply(tool_delta);
                    }
                    if semantic_delta {
                        saw_semantic_delta = true;
                        deadline =
                            tokio::time::Instant::now() + nonzero_timeout(timeouts.token_idle);
                    }
                }
            }
        }
    }

    if !done {
        let events = decoder
            .finish()
            .map_err(|error| stream_failure(error, visible_output, tool_executed))?;
        for event in events {
            match event {
                ToolSseEvent::Done => done = true,
                ToolSseEvent::Delta(delta) => {
                    if let Some(fragment) = delta.content.filter(|value| !value.is_empty()) {
                        forward_safe_content(
                            &fragment,
                            &mut content,
                            &mut forwarded_len,
                            visible_output,
                            tx,
                        )
                        .await;
                    }
                    for tool_delta in delta.tool_calls {
                        tool_calls
                            .entry(tool_delta.index)
                            .or_default()
                            .apply(tool_delta);
                    }
                }
            }
        }
    }
    if !done {
        return Err(stream_failure(
            ToolLoopError::Parse("SSE 在 [DONE] 前结束".into()),
            visible_output,
            tool_executed,
        ));
    }

    let mut tool_calls = tool_calls
        .into_iter()
        .map(|(index, call)| call.into_api_call(round, index))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| stream_failure(error, visible_output, tool_executed))?;
    if tool_calls.is_empty() {
        if let Some((name, arguments)) = parse_legacy_tool_use(&content) {
            tool_calls.push(ApiToolCall {
                id: format!("legacy_stream_tool_{round}"),
                call_type: "function".into(),
                function: ApiFunction { name, arguments },
            });
        } else if forwarded_len < content.len() {
            let pending = content[forwarded_len..].to_string();
            visible_output.push_str(&pending);
            let _ = tx.send(pending).await;
        }
    }
    Ok(StreamRound {
        content,
        tool_calls,
    })
}

/// OpenAI-compatible SSE 多轮工具循环。
///
/// `content` 增量会原样发送到 `tx`；结构化 `tool_calls` 仅在内部聚合，不会泄露给
/// 用户。工具一旦执行，后续错误都会保持不可从原始请求重放。
pub async fn run_tool_loop_stream(
    http: &reqwest::Client,
    req: &ToolLoopRequest<'_>,
    executor: &ToolExecutor,
    tx: mpsc::Sender<String>,
    timeouts: ToolStreamTimeouts,
) -> Result<String, ToolLoopError> {
    let mut messages = vec![ChatMessage {
        role: "system".into(),
        content: Some(req.system_prompt.to_string()),
        tool_calls: None,
        tool_call_id: None,
    }];
    for turn in req.history {
        messages.push(ChatMessage {
            role: turn.role.clone(),
            content: Some(turn.content.clone()),
            tool_calls: None,
            tool_call_id: None,
        });
    }
    messages.push(ChatMessage {
        role: "user".into(),
        content: Some(req.user_message.to_string()),
        tool_calls: None,
        tool_call_id: None,
    });

    let tools_payload = build_tools_payload(req.tools);
    let tool_rounds = req.max_rounds.max(1);
    let total_rounds = tool_rounds.saturating_add(1);
    let mut tool_executed = false;
    let mut visible_output = String::new();
    let mut safe_tool_output = None;
    let mut tool_call_counts = BTreeMap::<String, u32>::new();

    for round in 0..total_rounds {
        let finalization_round = round == tool_rounds;
        if finalization_round {
            messages.push(ChatMessage {
                role: "user".into(),
                content: Some(
                    "工具调用阶段已结束。禁止继续输出或请求任何工具调用；请仅根据已有工具结果直接给出最终中文答复。"
                        .into(),
                ),
                tool_calls: None,
                tool_call_id: None,
            });
        }
        let mut body = serde_json::json!({
            "model": req.model,
            "messages": messages,
            "stream": true,
            "max_tokens": req.max_output_tokens,
        });
        if let Some(temp) = req.temperature {
            body["temperature"] = serde_json::json!(temp);
        }
        if !finalization_round {
            body["tools"] = Value::Array(tools_payload.clone());
            body["tool_choice"] = Value::String("auto".into());
        }
        let send = apply_provider_auth(http.post(req.url), req.api_key)
            .json(&body)
            .send();
        let response_result =
            match tokio::time::timeout(Duration::from_secs(req.timeout_sec.max(1)), send).await {
                Err(_) => Err(stream_failure(
                    ToolLoopError::Timeout,
                    &visible_output,
                    tool_executed,
                )),
                Ok(Err(error)) => {
                    let error = if error.is_timeout() {
                        ToolLoopError::Timeout
                    } else {
                        ToolLoopError::Parse(error.to_string())
                    };
                    Err(stream_failure(error, &visible_output, tool_executed))
                }
                Ok(Ok(response)) => Ok(response),
            };
        let response = response_result
            .map_err(|error| recover_safe_tool_output(error, &visible_output, &safe_tool_output))?;

        let status = response.status();
        if !status.is_success() {
            let response_body = response.text().await.unwrap_or_default();
            return Err(recover_safe_tool_output(
                stream_failure(
                    ToolLoopError::Http {
                        status: status.as_u16(),
                        body: response_body,
                    },
                    &visible_output,
                    tool_executed,
                ),
                &visible_output,
                &safe_tool_output,
            ));
        }

        let streamed = consume_stream_round(
            response,
            &tx,
            timeouts,
            &mut visible_output,
            tool_executed,
            round,
        )
        .await
        .map_err(|error| recover_safe_tool_output(error, &visible_output, &safe_tool_output))?;
        if !streamed.tool_calls.is_empty() {
            if finalization_round {
                return Err(recover_safe_tool_output(
                    ToolLoopError::Tool("最终总结轮仍返回工具调用，已拒绝继续执行".into()),
                    &visible_output,
                    &safe_tool_output,
                ));
            }
            messages.push(ChatMessage {
                role: "assistant".into(),
                content: if streamed.content.is_empty() {
                    None
                } else {
                    Some(streamed.content)
                },
                tool_calls: Some(streamed.tool_calls.clone()),
                tool_call_id: None,
            });
            for tool_call in streamed.tool_calls {
                let tool_name = tool_call.function.name.clone();
                let limit = tool_call_limit(&tool_name);
                let count = tool_call_counts.entry(tool_name.clone()).or_default();
                if *count >= limit {
                    messages.push(ChatMessage {
                        role: "tool".into(),
                        content: Some(limited_tool_output(&tool_name, limit)),
                        tool_calls: None,
                        tool_call_id: Some(tool_call.id),
                    });
                    continue;
                }
                *count += 1;
                let started = Instant::now();
                let execution =
                    executor(tool_name.clone(), tool_call.function.arguments.clone()).await;
                match &execution {
                    Ok(output) => info!(
                        model = %req.model,
                        %tool_name,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        output_chars = output.chars().count(),
                        "Agent 工具执行成功"
                    ),
                    Err(error) => warn!(
                        model = %req.model,
                        %tool_name,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        %error,
                        "Agent 工具执行失败"
                    ),
                }
                let output = match execution {
                    Ok(output) => {
                        tool_executed = true;
                        output
                    }
                    Err(error) if is_read_only_tool(&tool_name) => {
                        failed_tool_output(&tool_name, &error)
                    }
                    Err(error) => return Err(ToolLoopError::Tool(error)),
                };
                if supports_direct_tool_fallback(&tool_name) && !output.trim().is_empty() {
                    safe_tool_output = Some(output.clone());
                }
                messages.push(ChatMessage {
                    role: "tool".into(),
                    content: Some(output),
                    tool_calls: None,
                    tool_call_id: Some(tool_call.id),
                });
            }
            continue;
        }

        if !streamed.content.trim().is_empty() {
            return Ok(streamed.content.trim().to_string());
        }
        if round + 1 < total_rounds {
            messages.push(ChatMessage {
                role: "user".into(),
                content: Some("请用简短中文回复用户；若已执法完毕请说明结果。".into()),
                tool_calls: None,
                tool_call_id: None,
            });
        }
    }

    if tool_executed {
        let error = ToolLoopError::Tool("工具已执行，但模型未生成最终回复；禁止从头重试".into());
        Err(recover_safe_tool_output(
            error,
            &visible_output,
            &safe_tool_output,
        ))
    } else {
        Ok(String::new())
    }
}

/// 兼容部分本地/免费模型把工具调用输出为文本 XML 的情况：
/// `<tool_use>{"name":"...","arguments":{...}}</tool_use>`。
fn parse_legacy_tool_use(content: &str) -> Option<(String, String)> {
    for (open, close) in [
        ("<tool_use>", "</tool_use>"),
        ("<tool_call>", "</tool_call>"),
    ] {
        let Some(tag_start) = content.find(open) else {
            continue;
        };
        let start = tag_start + open.len();
        let end = content[start..].find(close)? + start;
        let value: Value = serde_json::from_str(content[start..end].trim()).ok()?;
        let name = value.get("name")?.as_str()?.trim();
        if name.is_empty() {
            return None;
        }
        let arguments = value
            .get("arguments")
            .map(|arguments| {
                arguments
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| arguments.to_string())
            })
            .unwrap_or_else(|| "{}".into());
        return Some((name.to_string(), arguments));
    }

    // 兼容部分 OpenRouter 免费模型的动态标签格式：
    // `<tool_calls:id><tool_call:id>current_time\n{}</tool_call:id></tool_calls:id>`。
    let tag_start = content.find("<tool_call:")?;
    let body_start = content[tag_start..].find('>')? + tag_start + 1;
    let body_end = content[body_start..].find("</tool_call:")? + body_start;
    let body = content[body_start..body_end].trim();
    let mut lines = body.lines();
    let name = lines.next()?.trim();
    if name.is_empty() {
        return None;
    }
    let arguments = lines.collect::<Vec<_>>().join("\n");
    let arguments = if arguments.trim().is_empty() {
        "{}".to_string()
    } else {
        arguments.trim().to_string()
    };
    Some((name.to_string(), arguments))
}

pub fn demo_moderation_tools() -> Vec<ToolSpec> {
    vec![ToolSpec::new("ping", "健康检查，返回 pong")]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    /// 顺序响应器：第 N 次请求返回第 N 个模板，最后一个保持复用。
    /// 用于工具循环这类「同一 URL 多轮」场景，避免 wiremock 多 mock 路由歧义。
    struct SequenceResponder {
        counter: Arc<AtomicUsize>,
        templates: Vec<serde_json::Value>,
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

    struct TemplateSequenceResponder {
        counter: Arc<AtomicUsize>,
        templates: Vec<ResponseTemplate>,
    }

    impl Respond for TemplateSequenceResponder {
        fn respond(&self, _: &Request) -> ResponseTemplate {
            let idx = self.counter.fetch_add(1, Ordering::SeqCst);
            self.templates
                .get(idx)
                .or_else(|| self.templates.last())
                .cloned()
                .unwrap_or_else(|| ResponseTemplate::new(500))
        }
    }

    fn sequence(templates: Vec<serde_json::Value>) -> SequenceResponder {
        SequenceResponder {
            counter: Arc::new(AtomicUsize::new(0)),
            templates,
        }
    }

    fn template_sequence(templates: Vec<ResponseTemplate>) -> TemplateSequenceResponder {
        TemplateSequenceResponder {
            counter: Arc::new(AtomicUsize::new(0)),
            templates,
        }
    }

    fn stream_template(body: impl Into<String>) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_raw(body.into(), "text/event-stream")
    }

    fn complete_sse(deltas: &[serde_json::Value]) -> String {
        let mut body = String::new();
        for delta in deltas {
            body.push_str("data: ");
            body.push_str(&serde_json::json!({"choices": [{"delta": delta}]}).to_string());
            body.push_str("\n\n");
        }
        body.push_str("data: [DONE]\n\n");
        body
    }

    async fn delayed_sse_server(
        segments: Vec<(Duration, &'static str)>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test SSE server");
        let address = listener.local_addr().expect("test server address");
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = vec![0_u8; 4096];
            let _ = socket.read(&mut request).await.expect("read request");
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                      Connection: close\r\n\r\n",
                )
                .await
                .expect("write headers");
            socket.flush().await.expect("flush headers");
            for (delay, segment) in segments {
                tokio::time::sleep(delay).await;
                if socket.write_all(segment.as_bytes()).await.is_err() {
                    return;
                }
                if socket.flush().await.is_err() {
                    return;
                }
            }
        });
        (format!("http://{address}/chat/completions"), task)
    }

    #[tokio::test]
    async fn tool_loop_executes_then_returns_content() {
        let server = MockServer::start().await;
        let tool_call = serde_json::json!([{
            "id": "call_1",
            "type": "function",
            "function": { "name": "ping", "arguments": "{}" }
        }]);

        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(sequence(vec![
                serde_json::json!({
                    "choices": [{
                        "message": { "content": null, "tool_calls": tool_call }
                    }]
                }),
                serde_json::json!({
                    "choices": [{
                        "message": { "content": "pong ok", "tool_calls": null }
                    }]
                }),
            ]))
            .expect(2)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|name, _args| {
            Box::pin(async move {
                if name == "ping" {
                    Ok("pong".into())
                } else {
                    Err("unknown".into())
                }
            })
        });

        let req = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "gpt-test",
            system_prompt: "sys",
            history: &[],
            user_message: "hi",
            tools: &demo_moderation_tools(),
            max_rounds: 3,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let text = run_tool_loop(&http, &req, &executor).await.expect("loop");

        assert_eq!(text, "pong ok");
    }

    #[tokio::test]
    async fn single_round_no_tools_returns_content() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{ "message": { "content": "直接回复" } }]
            })))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|_name, _args| Box::pin(async { Ok(String::new()) }));

        let req = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "问",
            tools: &[],
            max_rounds: 2,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let text = run_tool_loop(&http, &req, &executor).await.expect("reply");
        assert_eq!(text, "直接回复");
    }

    #[test]
    fn parses_legacy_xml_tool_use_content() {
        let parsed =
            parse_legacy_tool_use(r#"<tool_use>{"name":"current_time","arguments":{}}</tool_use>"#)
                .expect("legacy tool call");
        assert_eq!(parsed.0, "current_time");
        assert_eq!(parsed.1, "{}");
    }

    #[test]
    fn parses_plain_tool_call_xml_content() {
        let parsed = parse_legacy_tool_use(
            r#"<tool_call>{"name":"websearch","arguments":{"query":"天气"}}</tool_call>"#,
        )
        .expect("plain legacy tool call");
        assert_eq!(parsed.0, "websearch");
        assert_eq!(parsed.1, r#"{"query":"天气"}"#);
    }

    #[test]
    fn parses_openrouter_dynamic_tool_call_tags() {
        let parsed = parse_legacy_tool_use(
            "<tool_calls:6124c78e>\n\
             <tool_call:6124c78e>current_time\n\
             </tool_call:6124c78e>\n\
             </tool_calls:6124c78e>",
        )
        .expect("dynamic tool call");
        assert_eq!(parsed.0, "current_time");
        assert_eq!(parsed.1, "{}");
    }

    #[tokio::test]
    async fn legacy_tool_use_is_executed_instead_of_leaking_to_user() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(sequence(vec![
                serde_json::json!({
                    "choices": [{"message": {"content": r#"<tool_use>
{"name":"current_time","arguments":{}}
</tool_use>"#}}]
                }),
                serde_json::json!({
                    "choices": [{"message": {"content": "现在是北京时间。"}}]
                }),
            ]))
            .expect(2)
            .mount(&server)
            .await;
        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|name, _args| {
            Box::pin(async move {
                assert_eq!(name, "current_time");
                Ok("当前时间：2026-07-19 05:00:00 +08:00".into())
            })
        });
        let req = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "现在几点",
            tools: &demo_moderation_tools(),
            max_rounds: 2,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let result = run_tool_loop(&reqwest::Client::new(), &req, &executor)
            .await
            .expect("legacy loop");
        assert_eq!(result, "现在是北京时间。");
    }

    #[tokio::test]
    async fn read_only_tool_failure_is_returned_to_model_for_final_answer() {
        let server = MockServer::start().await;
        let tool_call = serde_json::json!([{
            "id": "call_fetch",
            "type": "function",
            "function": { "name": "webfetch", "arguments": "{\"url\":\"https://example.com\"}" }
        }]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(sequence(vec![
                serde_json::json!({
                    "choices": [{"message": {"content": null, "tool_calls": tool_call}}]
                }),
                serde_json::json!({
                    "choices": [{"message": {"content": "网页读取超时，我暂时无法核实该链接。"}}]
                }),
            ]))
            .expect(2)
            .mount(&server)
            .await;
        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|name, _| {
            Box::pin(async move {
                assert_eq!(name, "webfetch");
                Err("域名解析超时".into())
            })
        });
        let req = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "看看这个链接",
            tools: &demo_moderation_tools(),
            max_rounds: 1,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };

        let result = run_tool_loop(&reqwest::Client::new(), &req, &executor)
            .await
            .expect("read-only failure should not abort the loop");
        assert_eq!(result, "网页读取超时，我暂时无法核实该链接。");
    }

    #[test]
    fn retry_safety_is_conservative_for_tool_errors() {
        assert!(ToolLoopError::Timeout.is_retry_safe());
        assert!(ToolLoopError::Http {
            status: 503,
            body: "busy".into(),
        }
        .is_retry_safe());
        assert!(ToolLoopError::Parse("bad json".into()).is_retry_safe());
        assert!(!ToolLoopError::Tool("executor failed".into()).is_retry_safe());
        assert!(!ToolLoopError::SafeToolOutput {
            output: "result".into(),
            reason: "timeout".into(),
        }
        .is_retry_safe());
    }

    #[test]
    fn every_error_kind_becomes_unsafe_after_tool_execution() {
        let errors = [
            ToolLoopError::Timeout,
            ToolLoopError::Http {
                status: 429,
                body: "rate limited".into(),
            },
            ToolLoopError::Parse("bad json".into()),
            ToolLoopError::Tool("executor failed".into()),
        ];

        for error in errors {
            assert!(!error.after_tool_execution().is_retry_safe());
        }
    }

    #[tokio::test]
    async fn parse_error_after_successful_tool_is_not_retry_safe() {
        let server = MockServer::start().await;
        let tool_call = serde_json::json!([{
            "id": "call_1",
            "type": "function",
            "function": { "name": "ping", "arguments": "{}" }
        }]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(template_sequence(vec![
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{
                        "message": { "content": null, "tool_calls": tool_call }
                    }]
                })),
                ResponseTemplate::new(200).set_body_string("not json"),
            ]))
            .expect(2)
            .mount(&server)
            .await;

        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|_name, _args| Box::pin(async { Ok("pong".into()) }));
        let req = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "ping",
            tools: &demo_moderation_tools(),
            max_rounds: 2,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };

        let error = run_tool_loop(&reqwest::Client::new(), &req, &executor)
            .await
            .expect_err("second response must fail parsing");
        assert!(!error.is_retry_safe());
        assert!(error.to_string().contains("解析失败"));
    }

    #[tokio::test]
    async fn http_error_after_successful_tool_is_not_retry_safe() {
        let server = MockServer::start().await;
        let tool_call = serde_json::json!([{
            "id": "call_1",
            "type": "function",
            "function": { "name": "ping", "arguments": "{}" }
        }]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(template_sequence(vec![
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{
                        "message": { "content": null, "tool_calls": tool_call }
                    }]
                })),
                ResponseTemplate::new(503).set_body_string("busy"),
            ]))
            .expect(2)
            .mount(&server)
            .await;

        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|_name, _args| Box::pin(async { Ok("pong".into()) }));
        let req = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "ping",
            tools: &demo_moderation_tools(),
            max_rounds: 2,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };

        let error = run_tool_loop(&reqwest::Client::new(), &req, &executor)
            .await
            .expect_err("second response must return HTTP error");
        assert!(!error.is_retry_safe());
        assert!(error.to_string().contains("HTTP 503"));
    }

    #[tokio::test]
    async fn timeout_after_successful_tool_is_not_retry_safe() {
        let server = MockServer::start().await;
        let tool_call = serde_json::json!([{
            "id": "call_1",
            "type": "function",
            "function": { "name": "ping", "arguments": "{}" }
        }]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(template_sequence(vec![
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{
                        "message": { "content": null, "tool_calls": tool_call }
                    }]
                })),
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(2))
                    .set_body_json(serde_json::json!({
                        "choices": [{"message": {"content": "late"}}]
                    })),
            ]))
            .expect(2)
            .mount(&server)
            .await;

        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|_name, _args| Box::pin(async { Ok("pong".into()) }));
        let req = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "ping",
            tools: &demo_moderation_tools(),
            max_rounds: 2,
            timeout_sec: 1,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };

        let error = run_tool_loop(&reqwest::Client::new(), &req, &executor)
            .await
            .expect_err("second response must time out");
        assert!(!error.is_retry_safe());
        assert!(error.to_string().contains("请求超时"));
    }

    #[tokio::test]
    async fn exhausting_rounds_after_tool_execution_is_not_retry_safe() {
        let server = MockServer::start().await;
        let tool_call = serde_json::json!([{
            "id": "call_1",
            "type": "function",
            "function": { "name": "ping", "arguments": "{}" }
        }]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{
                    "message": { "content": null, "tool_calls": tool_call }
                }]
            })))
            .expect(2)
            .mount(&server)
            .await;

        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|_name, _args| Box::pin(async { Ok("pong".into()) }));
        let req = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "ping",
            tools: &demo_moderation_tools(),
            max_rounds: 1,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };

        let error = run_tool_loop(&reqwest::Client::new(), &req, &executor)
            .await
            .expect_err("tool side effect without final text must not be replayed");
        assert!(!error.is_retry_safe());
    }

    #[tokio::test]
    async fn streamed_tool_loop_forwards_direct_content_deltas() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(stream_template(complete_sse(&[
                serde_json::json!({"content": "你"}),
                serde_json::json!({"content": "好"}),
            ])))
            .expect(1)
            .mount(&server)
            .await;

        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|_, _| Box::pin(async { Ok(String::new()) }));
        let request = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "hi",
            tools: &[],
            max_rounds: 1,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let (tx, mut rx) = mpsc::channel(8);
        let result = run_tool_loop_stream(
            &reqwest::Client::new(),
            &request,
            &executor,
            tx,
            ToolStreamTimeouts::default(),
        )
        .await
        .expect("streamed direct reply");

        assert_eq!(result, "你好");
        assert_eq!(rx.recv().await.as_deref(), Some("你"));
        assert_eq!(rx.recv().await.as_deref(), Some("好"));
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn streamed_tool_loop_aggregates_fragmented_call_then_streams_final_reply() {
        let server = MockServer::start().await;
        let first = complete_sse(&[
            serde_json::json!({
                "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "current_", "arguments": "{\"zone\":"}
                }]
            }),
            serde_json::json!({
                "tool_calls": [{
                    "index": 0,
                    "function": {"name": "time", "arguments": "\"Asia/Shanghai\"}"}
                }]
            }),
        ]);
        let second = complete_sse(&[
            serde_json::json!({"content": "现在"}),
            serde_json::json!({"content": " 12:00"}),
        ]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(template_sequence(vec![
                stream_template(first),
                stream_template(second),
            ]))
            .expect(2)
            .mount(&server)
            .await;

        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let executor: ToolExecutor = Box::new(move |name, arguments| {
            let observed = observed.clone();
            Box::pin(async move {
                assert_eq!(name, "current_time");
                assert_eq!(arguments, r#"{"zone":"Asia/Shanghai"}"#);
                observed.fetch_add(1, Ordering::SeqCst);
                Ok("2026-07-19 12:00:00 +08:00".into())
            })
        });
        let url = format!("{}/chat/completions", server.uri());
        let request = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "现在几点",
            tools: &demo_moderation_tools(),
            max_rounds: 2,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let (tx, mut rx) = mpsc::channel(8);
        let result = run_tool_loop_stream(
            &reqwest::Client::new(),
            &request,
            &executor,
            tx,
            ToolStreamTimeouts::default(),
        )
        .await
        .expect("streamed tool reply");

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(result, "现在 12:00");
        assert_eq!(rx.recv().await.as_deref(), Some("现在"));
        assert_eq!(rx.recv().await.as_deref(), Some(" 12:00"));
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn streamed_legacy_tool_json_is_executed_without_being_forwarded() {
        let server = MockServer::start().await;
        let first = complete_sse(&[
            serde_json::json!({"content": "<tool_"}),
            serde_json::json!({"content": "use>{\"name\":\"ping\",\"arguments\":{}}</tool_use>"}),
        ]);
        let second = complete_sse(&[serde_json::json!({"content": "已完成"})]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(template_sequence(vec![
                stream_template(first),
                stream_template(second),
            ]))
            .expect(2)
            .mount(&server)
            .await;
        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|name, arguments| {
            Box::pin(async move {
                assert_eq!(name, "ping");
                assert_eq!(arguments, "{}");
                Ok("pong".into())
            })
        });
        let request = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "ping",
            tools: &demo_moderation_tools(),
            max_rounds: 2,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let (tx, mut rx) = mpsc::channel(8);
        let result = run_tool_loop_stream(
            &reqwest::Client::new(),
            &request,
            &executor,
            tx,
            ToolStreamTimeouts::default(),
        )
        .await
        .expect("legacy stream tool reply");

        assert_eq!(result, "已完成");
        assert_eq!(rx.recv().await.as_deref(), Some("已完成"));
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn streamed_plain_tool_call_xml_is_not_forwarded() {
        let server = MockServer::start().await;
        let first = complete_sse(&[
            serde_json::json!({"content": "<tool_"}),
            serde_json::json!({"content": "call>{\"name\":\"ping\",\"arguments\":{}}</tool_call>"}),
        ]);
        let second = complete_sse(&[serde_json::json!({"content": "已完成"})]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(template_sequence(vec![
                stream_template(first),
                stream_template(second),
            ]))
            .expect(2)
            .mount(&server)
            .await;
        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|name, _| {
            Box::pin(async move {
                assert_eq!(name, "ping");
                Ok("pong".into())
            })
        });
        let request = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "ping",
            tools: &demo_moderation_tools(),
            max_rounds: 2,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let (tx, mut rx) = mpsc::channel(8);
        let result = run_tool_loop_stream(
            &reqwest::Client::new(),
            &request,
            &executor,
            tx,
            ToolStreamTimeouts::default(),
        )
        .await
        .expect("plain XML tool call should be handled internally");

        assert_eq!(result, "已完成");
        assert_eq!(rx.recv().await.as_deref(), Some("已完成"));
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn streamed_tool_loop_reports_first_token_timeout() {
        let (url, server) = delayed_sse_server(vec![(
            Duration::from_millis(100),
            "data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n\
             data: [DONE]\n\n",
        )])
        .await;
        let executor: ToolExecutor = Box::new(|_, _| Box::pin(async { Ok(String::new()) }));
        let request = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "hi",
            tools: &[],
            max_rounds: 1,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let (tx, _rx) = mpsc::channel(8);
        let error = run_tool_loop_stream(
            &reqwest::Client::new(),
            &request,
            &executor,
            tx,
            ToolStreamTimeouts::new(Duration::from_millis(20), Duration::from_secs(1)),
        )
        .await
        .expect_err("first token must time out");

        assert!(matches!(error, ToolLoopError::FirstTokenTimeout));
        assert!(error.is_retry_safe());
        server.await.expect("test server task");
    }

    #[tokio::test]
    async fn streamed_post_tool_round_uses_longer_first_token_timeout() {
        let (url, server) = delayed_sse_server(vec![(
            Duration::from_millis(60),
            "data: {\"choices\":[{\"delta\":{\"content\":\"总结\"}}]}\n\n\
             data: [DONE]\n\n",
        )])
        .await;
        let response = reqwest::Client::new()
            .post(url)
            .send()
            .await
            .expect("response headers");
        let (tx, mut rx) = mpsc::channel(8);
        let mut visible = String::new();
        let round = consume_stream_round(
            response,
            &tx,
            ToolStreamTimeouts::new(Duration::from_millis(10), Duration::from_secs(1))
                .with_after_tool_first_token(Duration::from_millis(150)),
            &mut visible,
            true,
            1,
        )
        .await
        .expect("post-tool timeout should allow the delayed summary");

        assert_eq!(round.content, "总结");
        assert_eq!(rx.recv().await.as_deref(), Some("总结"));
        server.await.expect("test server task");
    }

    #[tokio::test]
    async fn streamed_tool_loop_reports_idle_as_partial_after_visible_content() {
        let (url, server) = delayed_sse_server(vec![
            (
                Duration::ZERO,
                "data: {\"choices\":[{\"delta\":{\"content\":\"先\"}}]}\n\n",
            ),
            (
                Duration::from_millis(100),
                "data: {\"choices\":[{\"delta\":{\"content\":\"后\"}}]}\n\n\
                 data: [DONE]\n\n",
            ),
        ])
        .await;
        let executor: ToolExecutor = Box::new(|_, _| Box::pin(async { Ok(String::new()) }));
        let request = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "hi",
            tools: &[],
            max_rounds: 1,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let (tx, mut rx) = mpsc::channel(8);
        let error = run_tool_loop_stream(
            &reqwest::Client::new(),
            &request,
            &executor,
            tx,
            ToolStreamTimeouts::new(Duration::from_secs(1), Duration::from_millis(20)),
        )
        .await
        .expect_err("idle stream must fail");

        match error {
            ToolLoopError::Partial {
                partial_output,
                reason,
            } => {
                assert_eq!(partial_output, "先");
                assert!(reason.contains("空闲超时"));
            }
            other => panic!("expected partial, got {other:?}"),
        }
        assert_eq!(rx.recv().await.as_deref(), Some("先"));
        assert!(rx.recv().await.is_none());
        server.await.expect("test server task");
    }

    #[tokio::test]
    async fn streamed_tool_loop_requires_done_marker() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(stream_template(
                "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
            ))
            .mount(&server)
            .await;
        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|_, _| Box::pin(async { Ok(String::new()) }));
        let request = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "hi",
            tools: &[],
            max_rounds: 1,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let (tx, _rx) = mpsc::channel(8);
        let error = run_tool_loop_stream(
            &reqwest::Client::new(),
            &request,
            &executor,
            tx,
            ToolStreamTimeouts::default(),
        )
        .await
        .expect_err("EOF without DONE must fail");

        assert!(matches!(
            &error,
            ToolLoopError::Partial {
                partial_output,
                ..
            } if partial_output == "partial"
        ));
        assert!(!error.is_retry_safe());
    }

    #[tokio::test]
    async fn streamed_failure_after_tool_execution_is_not_retry_safe() {
        let server = MockServer::start().await;
        let tool_stream = complete_sse(&[serde_json::json!({
            "tool_calls": [{
                "index": 0,
                "id": "call_1",
                "function": {"name": "ping", "arguments": "{}"}
            }]
        })]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(template_sequence(vec![
                stream_template(tool_stream),
                ResponseTemplate::new(503).set_body_string("busy"),
            ]))
            .expect(2)
            .mount(&server)
            .await;
        let url = format!("{}/chat/completions", server.uri());
        let executions = Arc::new(AtomicUsize::new(0));
        let observed = executions.clone();
        let executor: ToolExecutor = Box::new(move |_, _| {
            let observed = observed.clone();
            Box::pin(async move {
                observed.fetch_add(1, Ordering::SeqCst);
                Ok("pong".into())
            })
        });
        let request = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "ping",
            tools: &demo_moderation_tools(),
            max_rounds: 2,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let (tx, _rx) = mpsc::channel(8);
        let error = run_tool_loop_stream(
            &reqwest::Client::new(),
            &request,
            &executor,
            tx,
            ToolStreamTimeouts::default(),
        )
        .await
        .expect_err("post-tool HTTP failure must be unsafe");

        assert_eq!(executions.load(Ordering::SeqCst), 1);
        assert!(!error.is_retry_safe());
        assert!(matches!(error, ToolLoopError::Tool(_)));
    }

    #[tokio::test]
    async fn streamed_news_tool_does_not_expose_raw_output_when_final_model_round_fails() {
        let server = MockServer::start().await;
        let tool_stream = complete_sse(&[serde_json::json!({
            "tool_calls": [{
                "index": 0,
                "id": "call_news",
                "function": {"name": "newssearch", "arguments": "{\"query\":\"最新新闻\"}"}
            }]
        })]);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(template_sequence(vec![
                stream_template(tool_stream),
                ResponseTemplate::new(503).set_body_string("busy"),
            ]))
            .expect(2)
            .mount(&server)
            .await;
        let url = format!("{}/chat/completions", server.uri());
        let executor: ToolExecutor = Box::new(|name, _| {
            Box::pin(async move {
                assert_eq!(name, "newssearch");
                Ok("1. 当日新闻\n链接：https://example.com/news".into())
            })
        });
        let request = ToolLoopRequest {
            url: &url,
            api_key: "k",
            model: "m",
            system_prompt: "sys",
            history: &[],
            user_message: "最新新闻",
            tools: &demo_moderation_tools(),
            max_rounds: 2,
            timeout_sec: 5,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            temperature: None,
        };
        let (tx, _rx) = mpsc::channel(8);
        let error = run_tool_loop_stream(
            &reqwest::Client::new(),
            &request,
            &executor,
            tx,
            ToolStreamTimeouts::default(),
        )
        .await
        .expect_err("safe tool output should be returned to dispatcher");

        assert!(matches!(error, ToolLoopError::Tool(_)));
    }

    #[test]
    fn only_structured_read_only_tools_support_direct_fallback() {
        assert!(supports_direct_tool_fallback("current_time"));
        assert!(supports_direct_tool_fallback("weather"));
        assert!(!supports_direct_tool_fallback("websearch"));
        assert!(!supports_direct_tool_fallback("newssearch"));
    }
}
