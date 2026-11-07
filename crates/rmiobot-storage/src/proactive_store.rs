//! 主动搭话的持久化：群活跃度抽样 + 每群开口额度。

use anyhow::Result;
use sqlx::SqlitePool;

/// 一个最近活跃的群及其最后一条消息时间（UTC，`YYYY-MM-DD HH:MM:SS`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatActivity {
    pub chat_id: i64,
    pub last_message_at: String,
}

/// 某个群的主动搭话状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProactiveState {
    pub chat_id: i64,
    pub last_sent_at: Option<String>,
    pub sent_today: i64,
    pub today_date: Option<String>,
}

#[derive(Clone)]
pub struct ProactiveStore {
    pool: SqlitePool,
}

impl ProactiveStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 最近 `days` 天内有过消息的群（只统计群聊，`chat_id < 0`），按最后活跃时间倒序。
    pub async fn active_chats(&self, days: i64) -> Result<Vec<ChatActivity>> {
        let window = format!("-{} days", days.clamp(1, 365));
        let rows = sqlx::query_as::<_, (i64, String)>(
            r#"
            SELECT chat_id, MAX(created_at) AS last_message_at
            FROM message_cache
            WHERE chat_id < 0 AND created_at >= datetime('now', ?)
            GROUP BY chat_id
            ORDER BY last_message_at DESC
            "#,
        )
        .bind(window)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(chat_id, last_message_at)| ChatActivity {
                chat_id,
                last_message_at,
            })
            .collect())
    }

    pub async fn state(&self, chat_id: i64) -> Result<Option<ProactiveState>> {
        let row = sqlx::query_as::<_, (i64, Option<String>, i64, Option<String>)>(
            r#"
            SELECT chat_id, last_sent_at, sent_today, today_date
            FROM proactive_state
            WHERE chat_id = ?
            "#,
        )
        .bind(chat_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(chat_id, last_sent_at, sent_today, today_date)| ProactiveState {
                chat_id,
                last_sent_at,
                sent_today,
                today_date,
            },
        ))
    }

    /// 该群最近 `limit` 条消息，格式化成 `username: text`，按时间正序。
    pub async fn recent_lines(&self, chat_id: i64, limit: u32) -> Result<Vec<String>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let rows = sqlx::query_as::<_, (Option<String>, String)>(
            r#"
            SELECT username, message_text
            FROM message_cache
            WHERE chat_id = ?
            ORDER BY message_id DESC
            LIMIT ?
            "#,
        )
        .bind(chat_id)
        .bind(limit.clamp(1, 30))
        .fetch_all(&self.pool)
        .await?;
        let mut lines = Vec::with_capacity(rows.len());
        for (username, text) in rows.into_iter().rev() {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                continue;
            }
            let name = username
                .map(|name| name.trim().trim_start_matches('@').to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "群友".to_string());
            lines.push(format!("{name}: {text}"));
        }
        Ok(lines)
    }

    /// 记录一次成功开口。日期变化时当日计数从 1 重新开始。
    pub async fn record_sent(&self, chat_id: i64, today: &str) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO proactive_state (chat_id, last_sent_at, sent_today, today_date, updated_at)
            VALUES (?, datetime('now'), 1, ?, datetime('now'))
            ON CONFLICT(chat_id) DO UPDATE SET
                last_sent_at = datetime('now'),
                sent_today = CASE
                    WHEN proactive_state.today_date = excluded.today_date
                    THEN proactive_state.sent_today + 1
                    ELSE 1
                END,
                today_date = excluded.today_date,
                updated_at = datetime('now')
            "#,
        )
        .bind(chat_id)
        .bind(today)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect_main;
    use crate::pool::in_memory_main_url;

    #[tokio::test]
    async fn record_sent_accumulates_and_resets_on_new_day() {
        let pool = connect_main(&in_memory_main_url("proactive_state_test"))
            .await
            .expect("pool");
        let store = ProactiveStore::new(pool);

        assert!(store.state(-100).await.expect("state").is_none());
        store.record_sent(-100, "2026-11-07").await.expect("first");
        store.record_sent(-100, "2026-11-07").await.expect("second");
        let state = store.state(-100).await.expect("state").expect("row");
        assert_eq!(state.sent_today, 2);
        assert_eq!(state.today_date.as_deref(), Some("2026-11-07"));
        assert!(state.last_sent_at.is_some());

        store.record_sent(-100, "2026-11-08").await.expect("next day");
        let state = store.state(-100).await.expect("state").expect("row");
        assert_eq!(state.sent_today, 1);
        assert_eq!(state.today_date.as_deref(), Some("2026-11-08"));
    }

    #[tokio::test]
    async fn active_chats_ignore_private_and_stale_messages() {
        let pool = connect_main(&in_memory_main_url("proactive_active_test"))
            .await
            .expect("pool");
        let cache = crate::MessageCacheStore::new(pool.clone());
        cache.append(-200, 1, 7, "alice", "群里有人吗").await.expect("group");
        cache.append(200, 2, 7, "alice", "私聊不参与").await.expect("private");
        let store = ProactiveStore::new(pool);
        let chats = store.active_chats(7).await.expect("active");
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].chat_id, -200);
        assert!(!chats[0].last_message_at.is_empty());

        let lines = store.recent_lines(-200, 5).await.expect("lines");
        assert_eq!(lines, vec!["alice: 群里有人吗".to_string()]);
    }
}
