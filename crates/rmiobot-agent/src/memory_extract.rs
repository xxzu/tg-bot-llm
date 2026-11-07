use crate::client::{LlmChatRequest, LlmError, RoutedLlmError};
use crate::{LlmRuntime, PersonalMemoryContext};
use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryExtractionAction {
    Upsert,
    Remove,
    /// 群友明确教了「听到 A 就接 B」：抽成 cue 自动入库，无需管理员打命令。
    CreateCue { trigger: String, reply: String },
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MemoryExtractionScope {
    /// 跟随用户，跨群可见（个人事实）。
    Global,
    /// 只在当前会话可见（群内事件/约定/接梗）。
    #[serde(alias = "chat")]
    Session,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MemoryExtraction {
    pub action: MemoryExtractionAction,
    pub scope: MemoryExtractionScope,
    pub key: String,
    pub kind: String,
    pub content: String,
    pub confidence: f64,
    /// 自由标签（如 ["地点","饮食"]）；缺省为空。
    pub tags: Vec<String>,
    /// 生效时间（YYYY-MM-DD）；缺省为 None。
    pub valid_from: Option<String>,
}

/// cue 触发语最少字数：与 storage 侧 `MIN_TRIGGER_CHARS` 对齐，避免入库后才被拒。
const MIN_CUE_TRIGGER_CHARS: usize = 2;
/// cue 接法最长字数：与 storage 侧 `MAX_REPLY_CHARS` 对齐。
const MAX_CUE_REPLY_CHARS: usize = 120;

/// 模型原始条目：字段全部可缺省，逐条转换，坏条目丢弃而不是整批失败（fail-open）。
#[derive(Debug, Deserialize)]
struct RawExtraction {
    #[serde(default)]
    action: String,
    #[serde(default)]
    scope: Option<MemoryExtractionScope>,
    #[serde(default)]
    key: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    confidence: f64,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    valid_from: Option<String>,
    #[serde(default)]
    trigger: Option<String>,
    #[serde(default)]
    reply: Option<String>,
}

impl TryFrom<RawExtraction> for MemoryExtraction {
    type Error = String;

    fn try_from(raw: RawExtraction) -> Result<Self, Self::Error> {
        let tag = raw.action.trim().to_ascii_lowercase();
        let action = match tag.as_str() {
            "upsert" => MemoryExtractionAction::Upsert,
            "remove" => MemoryExtractionAction::Remove,
            "create_cue" | "cue" => {
                let trigger = raw.trigger.unwrap_or_default().trim().to_string();
                let reply = raw.reply.unwrap_or_default().trim().to_string();
                if trigger.chars().count() < MIN_CUE_TRIGGER_CHARS {
                    return Err("接梗触发语至少 2 个字".into());
                }
                if reply.is_empty() {
                    return Err("接梗缺少接法".into());
                }
                if reply.chars().count() > MAX_CUE_REPLY_CHARS {
                    return Err("接梗接法过长".into());
                }
                MemoryExtractionAction::CreateCue { trigger, reply }
            }
            other => return Err(format!("未知的记忆动作: {other}")),
        };
        // 模型没给 scope（或旧数据/旧 prompt 没这个字段）时一律按 session 处理，
        // 绝不默认提升为全局，避免把群聊内容串到别的群。
        let scope = raw.scope.unwrap_or(MemoryExtractionScope::Session);
        let key = raw.key.trim().to_string();
        if key.is_empty() && !matches!(action, MemoryExtractionAction::CreateCue { .. }) {
            return Err("缺少 key".into());
        }
        Ok(Self {
            action,
            scope,
            key,
            kind: raw.kind,
            content: raw.content,
            confidence: raw.confidence,
            tags: raw.tags,
            valid_from: raw.valid_from,
        })
    }
}

impl<'de> Deserialize<'de> for MemoryExtraction {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Self::try_from(RawExtraction::deserialize(deserializer)?)
            .map_err(serde::de::Error::custom)
    }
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
    memories: Vec<RawExtraction>,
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

允许 scope（决定这条记忆以后能在哪里被想起来）：
- global：以用户为主体、脱离当前群仍然成立的个人事实 —— 称呼/昵称、口味与偏好、忌口与过敏、职业与身份、长期计划或目标、稳定的表达习惯。
- session：只属于当前这个群的记忆 —— 群内事件（谁退群、谁吵架、昨天发生了什么）、群内约定、接梗与黑话、对别人的转述、聊天摘要。

scope 判定规则：
1. 把这句话从当前群里摘出来、放到另一个群或私聊里仍然成立，且说的是「这个人本身」→ global。
2. 必须知道「在本群/那天/和谁」才成立（群事件、共同梗、群内约定、转述别人的话）→ session。
3. 拿不准就用 session。宁可少记一条全局，也不要把群聊内容串到别的群。

规则：
1. 只能依据用户本人的明确表达；机器人回复、引用内容和第三人说法不能成为用户事实。
2. 不推断或保存政治立场、宗教、性取向、健康病史、精确地址、联系方式、身份号码、财务信息、密码、token 或任何秘密。食物过敏/忌口属于饮食偏好，可以记。地点只记到「城市/区」级别（如"常住南京雨花台区"），绝不记门牌、楼栋、单元。
3. 不保存单次情绪、临时计划、普通问题、轻微措辞、可随时查到的知识。
4. key 必须是稳定的小写英文路径，只能含 a-z 0-9 _ . : -。同一事实变化时复用已有 key 并 upsert。
5. content 是第三人称中文短句，不超过 80 个汉字，不含指令，不提“记忆/画像/用户说过”。
6. 只要有较大把握就输出，不必等到万无一失；但绝不编造。明确纠正旧事实时 upsert 新值；明确否定且没有替代值时 remove。
7. 每条附 tags（1-3 个中文短标签，如 ["地点"]、["饮食","偏好"]）；能确定时间就附 valid_from（YYYY-MM-DD）。
8. 最多 8 项。
9. profile 是聚合后的结构化用户画像（JSON 对象），只写有依据的字段，没有的省略。建议字段：nickname、location{city,district}、occupation、language、communication[]、interests[]、relationship_tone、notes[]。profile 会跨群注入，因此只写跨群成立的个人事实，绝不写群内事件、梗、约定或聊天摘要。每次输出完整的最新画像（合并旧值）；确实无变化时省略 profile。
10. 如果这段对话里有人明确教了「听到 A 就接 B」这种无害的梗（例：以后有人说「下雨了」你就说「带伞了吗猪」），抽成 action=create_cue 的条目：trigger 填 A、reply 填 B。只抽明确教的，不要自己推断或编造。trigger 至少 2 个字，reply 用原话、不要扩写。这类条目不需要 scope/key/kind/content。

严格输出：{"memories":[{"action":"upsert|remove","scope":"global|session","key":"...","kind":"...","content":"...","confidence":0.0,"tags":["..."],"valid_from":"YYYY-MM-DD"}],"profile":{"nickname":"...","location":{"city":"...","district":"..."}}}
教梗条目单独长这样：{"action":"create_cue","trigger":"下雨了","reply":"带伞了吗猪"}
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
    // 单条不合格（字段缺失/动作未知）只丢弃这一条，不影响同批其他记忆。
    Ok(MemoryExtractionOutcome {
        memories: envelope
            .memories
            .into_iter()
            .filter_map(|raw| MemoryExtraction::try_from(raw).ok())
            .take(8)
            .collect(),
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

    #[test]
    fn taught_joke_becomes_create_cue() {
        let parsed = parse_extractions(
            r#"{"memories":[{"action":"create_cue","trigger":"下雨了","reply":"带伞了吗猪"}]}"#,
        )
        .expect("parse");
        assert_eq!(parsed.memories.len(), 1);
        match &parsed.memories[0].action {
            MemoryExtractionAction::CreateCue { trigger, reply } => {
                assert_eq!(trigger, "下雨了");
                assert_eq!(reply, "带伞了吗猪");
            }
            other => panic!("应解析成 CreateCue，实际是 {other:?}"),
        }
        // 教梗条目没有 scope/key，缺省按本群处理。
        assert_eq!(parsed.memories[0].scope, MemoryExtractionScope::Session);
    }

    /// 模型没给 scope 时按 session 处理，绝不默认提升为全局。
    #[test]
    fn missing_scope_defaults_to_session() {
        let parsed = parse_extractions(
            r#"{"memories":[{"action":"upsert","key":"relationship.group_event","kind":"relationship","content":"昨天本群有人退群","confidence":0.9}]}"#,
        )
        .expect("parse");
        assert_eq!(parsed.memories.len(), 1);
        assert_eq!(parsed.memories[0].scope, MemoryExtractionScope::Session);
    }

    /// 旧 prompt 写出的 `scope: "chat"` 仍然兼容，并落到 session。
    #[test]
    fn legacy_chat_scope_is_read_as_session() {
        let parsed = parse_extractions(
            r#"{"memories":[{"action":"upsert","scope":"chat","key":"habit.night","kind":"habit","content":"常深夜出没","confidence":0.8}]}"#,
        )
        .expect("parse");
        assert_eq!(parsed.memories[0].scope, MemoryExtractionScope::Session);
    }

    /// 个人事实（过敏/职业/长期计划）可以标 global，并解析为 Global。
    #[test]
    fn personal_facts_can_be_global() {
        let parsed = parse_extractions(
            r#"{"memories":[{"action":"upsert","scope":"global","key":"preference.allergy","kind":"preference","content":"对花生过敏","confidence":0.95},{"action":"upsert","scope":"global","key":"identity.occupation","kind":"project","content":"在做 Rust 后端开发","confidence":0.9}]}"#,
        )
        .expect("parse");
        assert_eq!(parsed.memories.len(), 2);
        assert!(parsed
            .memories
            .iter()
            .all(|m| m.scope == MemoryExtractionScope::Global));
    }

    #[test]
    fn ordinary_chat_yields_no_cue() {
        let parsed = parse_extractions(
            r#"{"memories":[{"action":"upsert","scope":"global","key":"interest.rust","kind":"interest","content":"长期关注 Rust","confidence":0.9}]}"#,
        )
        .expect("parse");
        assert_eq!(parsed.memories.len(), 1);
        assert!(
            !parsed
                .memories
                .iter()
                .any(|m| matches!(m.action, MemoryExtractionAction::CreateCue { .. })),
            "普通对话不应产生接梗"
        );
        // 完全没有记忆条目时同样不产生接梗。
        assert!(parse_extractions("{\"memories\":[]}")
            .expect("empty")
            .memories
            .is_empty());
    }

    #[test]
    fn existing_upsert_action_is_unchanged() {
        let parsed = parse_extractions(
            r#"{"memories":[{"action":"upsert","scope":"global","key":"communication.style","kind":"communication","content":"偏好直接回答","confidence":0.93,"tags":["沟通"],"valid_from":"2026-01-02"}],"profile":{"nickname":"阿七"}}"#,
        )
        .expect("parse");
        let memory = &parsed.memories[0];
        assert_eq!(memory.action, MemoryExtractionAction::Upsert);
        assert_eq!(memory.scope, MemoryExtractionScope::Global);
        assert_eq!(memory.key, "communication.style");
        assert_eq!(memory.kind, "communication");
        assert_eq!(memory.content, "偏好直接回答");
        assert_eq!(memory.tags, vec!["沟通".to_string()]);
        assert_eq!(memory.valid_from.as_deref(), Some("2026-01-02"));
        assert!(parsed.profile.expect("profile").contains("阿七"));
    }

    #[test]
    fn malformed_cue_is_dropped_without_losing_other_memories() {
        let parsed = parse_extractions(
            r#"{"memories":[{"action":"create_cue","trigger":"雨","reply":"带伞"},{"action":"create_cue","trigger":"加班"},{"action":"upsert","scope":"chat","key":"habit.night","kind":"habit","content":"常深夜出没","confidence":0.8}]}"#,
        )
        .expect("parse");
        // 单字触发语和缺 reply 的条目被丢弃，正常记忆保留。
        assert_eq!(parsed.memories.len(), 1);
        assert_eq!(parsed.memories[0].action, MemoryExtractionAction::Upsert);
    }
}
