//! 接梗（cue）运行时：存储适配 + 管理员命令解析。
//!
//! 命令：
//! - `/接梗 下雨了 → 带伞了吗猪`（也接受 `->` / `=>`）
//! - `/接梗列表`
//! - `/删梗 <id>`
//! - `/清梗`
//!
//! 所有约定只在本群生效，不跨群。

use std::sync::Arc;

use async_trait::async_trait;
use rmiobot_agent::{CueHint, CueProvider};
use rmiobot_storage::CueStore;
use tracing::{debug, warn};

/// 单条 cue 展示时的接法截断长度。
const LIST_REPLY_PREVIEW_CHARS: usize = 40;

/// 把 [`CueStore`] 适配成 agent 层的 [`CueProvider`]。
pub struct StorageCueProvider {
    store: CueStore,
}

impl StorageCueProvider {
    pub fn new(store: CueStore) -> Arc<Self> {
        Arc::new(Self { store })
    }
}

#[async_trait]
impl CueProvider for StorageCueProvider {
    async fn match_cues(&self, chat_id: i64, text: &str) -> Vec<CueHint> {
        match self.store.match_cues(chat_id, text).await {
            Ok(cues) => cues
                .into_iter()
                .map(|cue| CueHint {
                    id: cue.id,
                    trigger_text: cue.trigger_text,
                    reply_text: cue.reply_text,
                })
                .collect(),
            Err(error) => {
                // 接梗是锦上添花，查询失败绝不能阻断回复。
                warn!(?error, chat_id, "接梗匹配失败，本轮跳过注入");
                Vec::new()
            }
        }
    }

    async fn record_hit(&self, id: i64) {
        if let Err(error) = self.store.record_hit(id).await {
            debug!(?error, cue_id = id, "接梗命中记录失败");
        }
    }
}

/// 解析 `/接梗 A → B` 的主体部分，返回 (trigger, reply)。
pub fn parse_cue_body(rest: &str) -> Result<(String, String), &'static str> {
    const SEPARATORS: [&str; 3] = ["→", "->", "=>"];
    for separator in SEPARATORS {
        if let Some((trigger, reply)) = rest.split_once(separator) {
            let trigger = normalize(trigger);
            let reply = normalize(reply);
            if trigger.is_empty() {
                return Err("「→」前面要写触发语");
            }
            if reply.is_empty() {
                return Err("「→」后面要写接法");
            }
            return Ok((trigger, reply));
        }
    }
    Err("用法：/接梗 触发语 → 接法")
}

/// 渲染 `/接梗列表` 的回复；空列表给出引导。
pub fn render_cue_list(cues: &[rmiobot_storage::Cue]) -> String {
    if cues.is_empty() {
        return "📭 本群还没有接梗。用 /接梗 触发语 → 接法 教我一个，例如：\n/接梗 下雨了 → 带伞了吗猪".to_string();
    }
    let mut lines = vec![format!("📋 本群接梗（{} 条）", cues.len())];
    for cue in cues {
        let reply: String = cue
            .reply_text
            .chars()
            .take(LIST_REPLY_PREVIEW_CHARS)
            .collect();
        let suffix = if cue.reply_text.chars().count() > LIST_REPLY_PREVIEW_CHARS {
            "…"
        } else {
            ""
        };
        lines.push(format!(
            "\n#{} 「{}」→「{}{}」 · 命中 {} 次 · 到期 {}",
            cue.id, cue.trigger_text, reply, suffix, cue.hit_count, cue.expires_at
        ));
    }
    lines.push("\n/删梗 <id> 删除单条 · /清梗 清空本群".to_string());
    lines.join("")
}

fn normalize(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arrow_variants() {
        assert_eq!(
            parse_cue_body(" 下雨了 → 带伞了吗猪 ").expect("arrow"),
            ("下雨了".to_string(), "带伞了吗猪".to_string())
        );
        assert_eq!(
            parse_cue_body("下雨了 -> 带伞了吗猪").expect("ascii arrow"),
            ("下雨了".to_string(), "带伞了吗猪".to_string())
        );
        assert_eq!(
            parse_cue_body("下雨了 => 带伞了吗猪").expect("fat arrow"),
            ("下雨了".to_string(), "带伞了吗猪".to_string())
        );
    }

    #[test]
    fn rejects_missing_parts() {
        assert!(parse_cue_body("下雨了").is_err());
        assert!(parse_cue_body("→ 带伞了吗猪").is_err());
        assert!(parse_cue_body("下雨了 →").is_err());
    }

    #[test]
    fn renders_empty_list_hint() {
        assert!(render_cue_list(&[]).contains("/接梗"));
    }
}
