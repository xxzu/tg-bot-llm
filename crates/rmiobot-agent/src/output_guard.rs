//! Model-output safety guard.
//!
//! Direction chosen after the July 2026 fallback incident: reject pathological output before it
//! reaches Telegram or conversation history, while keeping the checks provider-independent.

use crate::tool_loop::HistoryTurn;
use std::collections::HashMap;

pub fn validate_model_output(text: &str, max_chars: usize) -> Result<(), String> {
    validate_model_output_prefix(text, max_chars)?;

    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() >= 20 {
        let mut counts = HashMap::new();
        for line in &lines {
            *counts.entry(*line).or_insert(0usize) += 1;
        }
        let repeated = counts.values().copied().max().unwrap_or(0);
        if repeated >= 8 && repeated * 3 >= lines.len() {
            return Err("模型输出包含大量重复行".into());
        }
    }

    Ok(())
}

/// 可在 SSE 每个增量到达时执行的前缀校验；不会把尚未完成的 Markdown 等中间态误判。
pub fn validate_model_output_prefix(text: &str, max_chars: usize) -> Result<(), String> {
    let chars = text.chars().count();
    if chars == 0 {
        return Err("模型返回空内容".into());
    }
    if chars > max_chars.max(1) {
        return Err(format!("模型输出过长（{chars} > {max_chars} 字符）"));
    }

    let lowered = text.to_ascii_lowercase();
    const INTERNAL_MARKERS: [&str; 7] = [
        "</think>",
        "<tool_call",
        "<tool_use>",
        "</tool_use>",
        "<arg_key>",
        "<arg_value>",
        "recipient=",
    ];
    if let Some(marker) = INTERNAL_MARKERS
        .iter()
        .find(|marker| lowered.contains(**marker))
    {
        return Err(format!("模型泄漏内部标记 `{marker}`"));
    }

    const DEGENERATION_MARKERS: [&str; 4] = ["n = t.", "n = t.user", "t.exe_fo", "user\""];
    if let Some(marker) = DEGENERATION_MARKERS
        .iter()
        .find(|marker| lowered.matches(**marker).count() >= 3)
    {
        return Err(format!("模型输出出现退化片段 `{marker}`"));
    }

    Ok(())
}

/// Keep newest turns within a total character budget. An individually oversized turn is dropped
/// instead of truncated so malformed model output cannot leave a misleading fragment.
pub fn apply_history_char_budget(turns: Vec<HistoryTurn>, max_chars: usize) -> Vec<HistoryTurn> {
    if max_chars == 0 {
        return Vec::new();
    }
    let mut remaining = max_chars;
    let mut kept = Vec::new();
    for turn in turns.into_iter().rev() {
        let chars = turn.content.chars().count();
        if chars <= remaining {
            remaining -= chars;
            kept.push(turn);
        }
    }
    kept.reverse();
    kept
}

pub fn limit_short_term_memory(turns: Vec<HistoryTurn>, rounds: u32) -> Vec<HistoryTurn> {
    let max_turns = rounds.saturating_mul(2) as usize;
    if max_turns == 0 {
        return Vec::new();
    }
    let skip = turns.len().saturating_sub(max_turns);
    turns.into_iter().skip(skip).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_incident_patterns() {
        assert!(validate_model_output("好</think>坏", 1_000).is_err());
        assert!(validate_model_output("user\" x user\" y user\"", 1_000).is_err());
        assert!(validate_model_output(&"，\n".repeat(30), 1_000).is_err());
    }

    #[test]
    fn accepts_normal_reply() {
        assert!(validate_model_output("喵～我在，有什么事？", 1_000).is_ok());
    }

    #[test]
    fn prefix_guard_rejects_length_and_internal_markers() {
        assert!(validate_model_output_prefix("1234", 3).is_err());
        assert!(validate_model_output_prefix("safe <tool_call", 1_000).is_err());
        assert!(validate_model_output_prefix("**尚未闭合", 1_000).is_ok());
    }

    #[test]
    fn history_budget_keeps_newest_complete_turns() {
        let turns = vec![
            HistoryTurn {
                role: "assistant".into(),
                content: "123456".into(),
            },
            HistoryTurn {
                role: "user".into(),
                content: "abc".into(),
            },
            HistoryTurn {
                role: "assistant".into(),
                content: "最新".into(),
            },
        ];
        let kept = apply_history_char_budget(turns, 5);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].content, "abc");
        assert_eq!(kept[1].content, "最新");
    }

    #[test]
    fn short_term_memory_keeps_only_five_latest_rounds() {
        let turns: Vec<_> = (0..14)
            .map(|index| HistoryTurn {
                role: if index % 2 == 0 { "user" } else { "assistant" }.into(),
                content: format!("turn-{index}"),
            })
            .collect();
        let kept = limit_short_term_memory(turns, 5);
        assert_eq!(kept.len(), 10);
        assert_eq!(kept[0].content, "turn-4");
        assert_eq!(kept[9].content, "turn-13");
        assert!(limit_short_term_memory(kept, 0).is_empty());
    }
}
