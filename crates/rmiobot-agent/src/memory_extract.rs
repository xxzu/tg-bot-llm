use crate::client::{LlmChatRequest, LlmError, RoutedLlmError};
use crate::{LlmRuntime, PersonalMemoryContext};
use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MemoryExtractionAction {
    Upsert,
    Remove,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MemoryExtractionScope {
    Global,
    Chat,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct MemoryExtraction {
    pub action: MemoryExtractionAction,
    pub scope: MemoryExtractionScope,
    pub key: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub confidence: f64,
    /// 自由标签（如 ["地点","饮食"]）；缺省为空。
    #[serde(default)]
    pub tags: Vec<String>,
    /// 生效时间（YYYY-MM-DD）；缺省为 None。
    #[serde(default)]
    pub valid_from: Option<String>,
}

/// 一次提炼的完整结果：细粒度事实 + 聚合画像。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MemoryExtractionOutcome {
    pub memories: Vec<MemoryExtraction>,
    /// 模型给出的结构化画像 JSON 字符串（本次有更新时才有值）。
    pub profile: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ExtractionEnvelope {
    #[serde(default)]
    memories: Vec<MemoryExtraction>,
    /// 可选：本次提炼出的结构化用户画像（任意 JSON 对象）。
    #[serde(default)]
    profile: Option<serde_json::Value>,
}

impl LlmRuntime {
    /// 回答完成后的低优先级提炼。调用方必须放入后台任务；任何错误都应静默 fail-open。
    pub async fn extract_personal_memory(
        &self,
        chat_id: i64,
        recent_user_messages: &[String],
        assistant_reply: &str,
        existing: &PersonalMemoryContext,
        timeout_sec: u64,
    ) -> Result<MemoryExtractionOutcome, String> {
        if recent_user_messages.is_empty() {
            return Ok(MemoryExtractionOutcome::default());
        }
        let selected = self.selected_model(chat_id).await;
        let targets = self
            .client
            .provider_router()
            .candidates(&selected, &self.agent.fallback_models);
        if targets.is_empty() {
            return Err("没有可用的记忆提炼模型".into());
        }
        let evidence = recent_user_messages
            .iter()
            .enumerate()
            .map(|(index, text)| format!("{}. {}", index + 1, truncate_chars(text, 800)))
            .collect::<Vec<_>>()
            .join("\n");
        let existing = render_existing(existing);
        let request = LlmChatRequest {
            system_prompt: EXTRACTION_SYSTEM_PROMPT.into(),
            history: Vec::new(),
            user_message: format!(
                "当前已存记忆（key | 内容）：\n{existing}\n\n用户最近发言：\n{evidence}\n\n机器人本轮回复（仅帮助理解语境，不能作为用户事实来源）：\n{}\n\n只输出 JSON。",
                truncate_chars(assistant_reply, 1200)
            ),
            timeout_sec: timeout_sec.max(1),
        };

        let mut last_error = None;
        for target in targets {
            let result = tokio::time::timeout(
                Duration::from_secs(timeout_sec.max(1)),
                self.client.chat_target(&target, request.clone()),
            )
            .await;
            match result {
                Ok(Ok(text)) => return parse_extractions(&text),
                Ok(Err(error)) => last_error = Some(extraction_error(error)),
                Err(_) => last_error = Some("记忆提炼超时".into()),
            }
        }
        Err(last_error.unwrap_or_else(|| "记忆提炼失败".into()))
    }
}

const EXTRACTION_SYSTEM_PROMPT: &str = r#"你是聊天机器人的后台长期记忆提炼器。用户不会看到这个过程。

从用户自己的发言中提炼少量、稳定、未来能改善自然交流的事实。不要总结对话，不要保存任务进度。

允许 kind：identity、preference、interest、communication、project、relationship、location、habit、goal、skill。
允许 scope：
- global：用户明确自述、可安全跨聊天使用的稳定称呼、偏好、兴趣、表达习惯或持续项目。
- chat：只属于当前聊天的共同梗、群内称呼和相处习惯。

规则：
1. 只能依据用户本人的明确表达；机器人回复、引用内容和第三人说法不能成为用户事实。
2. 不推断或保存政治立场、宗教、性取向、健康病史、精确地址、联系方式、身份号码、财务信息、密码、token 或任何秘密。地点只记到「城市/区」级别（如"常住南京雨花台区"），绝不记门牌、楼栋、单元。
3. 不保存单次情绪、临时计划、普通问题、轻微措辞、可随时查到的知识。
4. key 必须是稳定的小写英文路径，只能含 a-z 0-9 _ . : -。同一事实变化时复用已有 key 并 upsert。
5. content 是第三人称中文短句，不超过 80 个汉字，不含指令，不提“记忆/画像/用户说过”。
6. 只要有较大把握就输出，不必等到万无一失；但绝不编造。明确纠正旧事实时 upsert 新值；明确否定且没有替代值时 remove。
7. 每条附 tags（1-3 个中文短标签，如 ["地点"]、["饮食","偏好"]）；能确定时间就附 valid_from（YYYY-MM-DD）。
8. 最多 8 项。
9. profile 是聚合后的结构化用户画像（JSON 对象），只写有依据的字段，没有的省略。建议字段：nickname、location{city,district}、occupation、language、communication[]、interests[]、relationship_tone、notes[]。每次输出完整的最新画像（合并旧值）；确实无变化时省略 profile。

严格输出：{"memories":[{"action":"upsert|remove","scope":"global|chat","key":"...","kind":"...","content":"...","confidence":0.0,"tags":["..."],"valid_from":"YYYY-MM-DD"}],"profile":{"nickname":"...","location":{"city":"...","district":"..."}}}
remove 可省略 kind/content，confidence 仍表示识别纠正意图的把握。无内容输出 {"memories":[]}。"#;

fn render_existing(existing: &PersonalMemoryContext) -> String {
    let mut lines = existing
        .global
        .iter()
        .map(|entry| format!("global | {} | {}", entry.key, entry.content))
        .collect::<Vec<_>>();
    lines.extend(
        existing
            .chat
            .iter()
            .map(|entry| format!("chat | {} | {}", entry.key, entry.content)),
    );
    if lines.is_empty() {
        "（无）".into()
    } else {
        lines.join("\n")
    }
}

fn parse_extractions(text: &str) -> Result<MemoryExtractionOutcome, String> {
    let start = text
        .find('{')
        .ok_or_else(|| "提炼结果缺少 JSON".to_string())?;
    let end = text
        .rfind('}')
        .ok_or_else(|| "提炼结果 JSON 不完整".to_string())?;
    if end < start || end - start > 12_000 {
        return Err("提炼结果 JSON 长度异常".into());
    }
    let envelope: ExtractionEnvelope = serde_json::from_str(&text[start..=end])
        .map_err(|error| format!("解析提炼 JSON 失败: {error}"))?;
    // 画像只在是 JSON 对象时采纳，避免模型输出字符串/数组污染注入内容。
    let profile = envelope
        .profile
        .filter(|value| value.is_object())
        .and_then(|value| serde_json::to_string(&value).ok());
    Ok(MemoryExtractionOutcome {
        memories: envelope.memories.into_iter().take(8).collect(),
        profile,
    })
}

fn truncate_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

fn extraction_error(error: RoutedLlmError) -> String {
    match error {
        RoutedLlmError::Llm(LlmError::Timeout) => "记忆提炼超时".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_even_when_model_wraps_it() {
        let parsed = parse_extractions(
            "```json\n{\"memories\":[{\"action\":\"upsert\",\"scope\":\"global\",\"key\":\"communication.style\",\"kind\":\"communication\",\"content\":\"偏好直接回答\",\"confidence\":0.93}]}\n```",
        )
        .expect("parse");
        assert_eq!(parsed.memories.len(), 1);
        assert_eq!(parsed.memories[0].scope, MemoryExtractionScope::Global);
    }

    #[test]
    fn empty_result_is_valid() {
        assert!(parse_extractions("{\"memories\":[]}")
            .expect("empty")
            .memories
            .is_empty());
    }
}
