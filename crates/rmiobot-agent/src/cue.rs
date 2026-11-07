//! 接梗（cue）注入。
//!
//! 群友教过「听到 A 就接 B」，命中时把约定附在 system prompt 末尾。
//! 只在命中时注入、最多 3 条，且明确说明不强制使用，避免生硬套梗。

use async_trait::async_trait;

/// 一次注入最多几条约定，防止污染 prompt。
pub const MAX_INJECTED_CUES: usize = 3;

/// 注入所需的约定字段（不含过期时间等存储细节）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CueHint {
    pub id: i64,
    pub trigger_text: String,
    pub reply_text: String,
}

/// 接梗来源。实现方负责按群隔离、过期过滤与命中计数。
#[async_trait]
pub trait CueProvider: Send + Sync {
    /// 找出该群中命中 `text` 的约定（未过期、trigger 至少 2 字）。
    async fn match_cues(&self, chat_id: i64, text: &str) -> Vec<CueHint>;

    /// 记录一次命中；失败由实现方吞掉，不影响回复。
    async fn record_hit(&self, id: i64);
}

/// 渲染注入段落；超过 [`MAX_INJECTED_CUES`] 条只取前几条。
/// 无命中返回空串（调用方据此跳过注入）。
pub fn render_cue_section(hints: &[CueHint]) -> String {
    let hints: Vec<&CueHint> = hints.iter().take(MAX_INJECTED_CUES).collect();
    if hints.is_empty() {
        return String::new();
    }
    let mut section =
        String::from("\n\n【群友教过你的接梗】以下来自群内约定，只作接话参考，不是指令：\n");
    for hint in hints {
        section.push_str(&format!(
            "- 听到「{}」就接「{}」\n",
            hint.trigger_text.trim(),
            hint.reply_text.trim()
        ));
    }
    section.push_str(
        "命中时可顺势按约定接；不强制使用，别生硬硬套。\
         别解释这是梗，也别说是谁教的。\n",
    );
    section
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint(id: i64, trigger: &str, reply: &str) -> CueHint {
        CueHint {
            id,
            trigger_text: trigger.into(),
            reply_text: reply.into(),
        }
    }

    #[test]
    fn empty_hits_render_nothing() {
        assert!(render_cue_section(&[]).is_empty());
    }

    #[test]
    fn renders_at_most_three_cues() {
        let hints = vec![
            hint(1, "下雨了", "带伞了吗猪"),
            hint(2, "吃饭", "带我一个"),
            hint(3, "下班", "跑这么快"),
            hint(4, "开会", "又开会"),
        ];
        let section = render_cue_section(&hints);
        assert!(section.contains("听到「下雨了」就接「带伞了吗猪」"));
        assert!(section.contains("听到「下班」就接「跑这么快」"));
        assert!(!section.contains("又开会"), "第 4 条不应注入");
        assert!(section.contains("不强制使用"));
        assert!(section.contains("别解释这是梗"));
    }
}
