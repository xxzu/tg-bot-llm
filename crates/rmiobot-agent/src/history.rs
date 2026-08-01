//! 多轮历史注入抽象（对标 gemini `utils/history_compress.py` + 历史拼接）。
//!
//! `LlmDispatcher` 不直接依赖 storage，而是依赖此 trait，由 bin 注入实现，便于解耦与单测。

use crate::tool_loop::HistoryTurn;
use async_trait::async_trait;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistorySearchResult {
    pub message_id: i32,
    pub user_id: i64,
    pub username: String,
    pub text: String,
    pub created_at: String,
}

/// 群历史检索的结构化条件。`chat_id` 由运行时注入，不允许模型传入。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistorySearchQuery {
    pub query: String,
    pub user_id: Option<i64>,
    pub username: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub limit: u32,
    pub offset: u32,
}

#[async_trait]
pub trait HistoryProvider: Send + Sync {
    /// 返回某 chat 最近 `max_messages` 条历史（按时间正序，user/assistant 交替）。
    async fn recent_history(&self, chat_id: i64, max_messages: u32) -> Vec<HistoryTurn>;

    async fn search_history(
        &self,
        _chat_id: i64,
        _query: &HistorySearchQuery,
    ) -> Vec<HistorySearchResult> {
        Vec::new()
    }
}

/// 历史压缩：超过 `keep` 条时仅保留最近 `keep`，并在头部插入省略摘要提示。
/// MVP 采用「截断 + 省略提示」（对齐任务「可先简单截断 + 可选摘要」）。
pub fn compress_history(turns: Vec<HistoryTurn>, keep: usize) -> Vec<HistoryTurn> {
    if keep == 0 {
        return Vec::new();
    }
    if turns.len() <= keep {
        return turns;
    }
    let dropped = turns.len() - keep;
    let mut out = Vec::with_capacity(keep + 1);
    out.push(HistoryTurn {
        role: "system".to_string(),
        content: format!("（为节省上下文，已省略更早的 {dropped} 条历史消息）"),
    });
    out.extend(turns.into_iter().skip(dropped));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turns(n: usize) -> Vec<HistoryTurn> {
        (0..n)
            .map(|i| HistoryTurn {
                role: if i % 2 == 0 { "user" } else { "assistant" }.to_string(),
                content: format!("m{i}"),
            })
            .collect()
    }

    #[test]
    fn under_keep_unchanged() {
        let t = turns(3);
        let out = compress_history(t.clone(), 5);
        assert_eq!(out, t);
    }

    #[test]
    fn over_keep_truncates_with_summary() {
        let out = compress_history(turns(10), 4);
        assert_eq!(out.len(), 5); // 1 摘要 + 4 最近
        assert_eq!(out[0].role, "system");
        assert!(out[0].content.contains("已省略更早的 6 条"));
        assert_eq!(out[1].content, "m6");
        assert_eq!(out[4].content, "m9");
    }

    #[test]
    fn keep_zero_empties() {
        assert!(compress_history(turns(3), 0).is_empty());
    }
}
