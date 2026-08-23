//! 多轮会话历史存储（对标 gemini message 历史注入）。
//! 按 chat 维度顺序记录 user / assistant 消息，供 dispatcher 取最近 N 条注入 LLM。

use anyhow::Result;
use sqlx::SqlitePool;

pub const ROLE_USER: &str = "user";
pub const ROLE_ASSISTANT: &str = "assistant";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationMessage {
    pub user_id: i64,
    pub role: String,
    pub content: String,
    pub message_id: i32,
}

#[derive(Clone)]
pub struct ConversationStore {
    pool: SqlitePool,
}

impl ConversationStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 追加一条消息。空内容直接忽略。
    pub async fn append(
        &self,
        chat_id: i64,
        user_id: i64,
        role: &str,
        content: &str,
        message_id: i32,
    ) -> Result<()> {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        sqlx::query(
            r#"
            INSERT INTO conversation_messages (chat_id, user_id, role, content, message_id)
            VALUES (?, ?, ?, ?, ?)
            "#,
        )
        .bind(chat_id)
        .bind(user_id)
        .bind(role)
        .bind(trimmed)
        .bind(message_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn append_user(
        &self,
        chat_id: i64,
        user_id: i64,
        content: &str,
        message_id: i32,
    ) -> Result<()> {
        self.append(chat_id, user_id, ROLE_USER, content, message_id)
            .await
    }

    pub async fn append_assistant(
        &self,
        chat_id: i64,
        content: &str,
        message_id: i32,
    ) -> Result<()> {
        self.append(chat_id, 0, ROLE_ASSISTANT, content, message_id)
            .await
    }

    /// 取最近 `max_messages` 条消息（按时间正序返回）。
    pub async fn recent(
        &self,
        chat_id: i64,
        max_messages: u32,
    ) -> Result<Vec<ConversationMessage>> {
        if max_messages == 0 {
            return Ok(Vec::new());
        }
        // 先按 id 倒序取最近 N，再翻转为正序。
        let rows: Vec<(i64, String, String, i32)> = sqlx::query_as(
            r#"
            SELECT user_id, role, content, message_id FROM (
                SELECT id, user_id, role, content, message_id FROM conversation_messages
                WHERE chat_id = ?
                ORDER BY id DESC
                LIMIT ?
            ) ORDER BY id ASC
            "#,
        )
        .bind(chat_id)
        .bind(max_messages as i64)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(user_id, role, content, message_id)| ConversationMessage {
                user_id,
                role,
                content,
                message_id,
            })
            .collect())
    }

    /// 取当前 chat 中某个用户最近的发言，供回答后的个性化记忆提炼使用。
    pub async fn recent_user_messages(
        &self,
        chat_id: i64,
        user_id: i64,
        max_messages: u32,
    ) -> Result<Vec<String>> {
        if max_messages == 0 || user_id <= 0 {
            return Ok(Vec::new());
        }
        let rows: Vec<(String,)> = sqlx::query_as(
            r#"
            SELECT content FROM (
                SELECT id, content FROM conversation_messages
                WHERE chat_id = ? AND user_id = ? AND role = ?
                ORDER BY id DESC
                LIMIT ?
            ) ORDER BY id ASC
            "#,
        )
        .bind(chat_id)
        .bind(user_id)
        .bind(ROLE_USER)
        .bind(max_messages as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(content,)| content).collect())
    }

    /// 清理某 chat 早于保留窗口的旧消息（避免无限增长）。保留最近 `keep` 条。
    pub async fn prune(&self, chat_id: i64, keep: u32) -> Result<u64> {
        let res = sqlx::query(
            r#"
            DELETE FROM conversation_messages
            WHERE chat_id = ?
              AND id NOT IN (
                SELECT id FROM conversation_messages
                WHERE chat_id = ?
                ORDER BY id DESC
                LIMIT ?
              )
            "#,
        )
        .bind(chat_id)
        .bind(chat_id)
        .bind(keep as i64)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::{connect_main, in_memory_main_url};

    async fn store(name: &str) -> ConversationStore {
        let url = in_memory_main_url(name);
        let pool = connect_main(&url).await.expect("connect");
        ConversationStore::new(pool)
    }

    #[tokio::test]
    async fn append_and_recent_in_order() {
        let s = store("conv_order").await;
        s.append_user(1, 10, "你好", 1).await.unwrap();
        s.append_assistant(1, "你好呀", 2).await.unwrap();
        s.append_user(1, 10, "讲讲 Rust", 3).await.unwrap();
        let recent = s.recent(1, 10).await.unwrap();
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0].content, "你好");
        assert_eq!(recent[2].content, "讲讲 Rust");
        assert_eq!(recent[1].role, ROLE_ASSISTANT);
        assert_eq!(recent[0].user_id, 10);
        assert_eq!(recent[2].message_id, 3);
    }

    #[tokio::test]
    async fn recent_limits_to_n() {
        let s = store("conv_limit").await;
        for i in 0..10 {
            s.append_user(2, 1, &format!("m{i}"), i).await.unwrap();
        }
        let recent = s.recent(2, 3).await.unwrap();
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0].content, "m7");
        assert_eq!(recent[2].content, "m9");
    }

    #[tokio::test]
    async fn empty_content_ignored() {
        let s = store("conv_empty").await;
        s.append_user(3, 1, "   ", 1).await.unwrap();
        assert!(s.recent(3, 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn prune_keeps_recent() {
        let s = store("conv_prune").await;
        for i in 0..10 {
            s.append_user(4, 1, &format!("m{i}"), i).await.unwrap();
        }
        let removed = s.prune(4, 3).await.unwrap();
        assert_eq!(removed, 7);
        let recent = s.recent(4, 100).await.unwrap();
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0].content, "m7");
    }
}
