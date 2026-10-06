use anyhow::Result;
use sqlx::SqlitePool;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedMessage {
    pub chat_id: i64,
    pub message_id: i32,
    pub user_id: i64,
    pub username: String,
    pub message_text: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownGroupMember {
    pub user_id: i64,
    pub username: String,
    pub last_seen: String,
}

#[derive(Clone)]
pub struct MessageCacheStore {
    pool: SqlitePool,
}

impl MessageCacheStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn append(
        &self,
        chat_id: i64,
        message_id: i32,
        user_id: i64,
        username: &str,
        message_text: &str,
    ) -> Result<()> {
        let text = message_text.trim();
        if text.is_empty() {
            return Ok(());
        }
        sqlx::query(
            r#"
            INSERT INTO message_cache (
                chat_id, message_id, user_id, username, message_text
            ) VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(chat_id, message_id) DO UPDATE SET
                user_id=excluded.user_id,
                username=excluded.username,
                message_text=excluded.message_text
            "#,
        )
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .bind(username)
        .bind(text)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn search(
        &self,
        chat_id: i64,
        query: &str,
        limit: u32,
    ) -> Result<Vec<CachedMessage>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let pattern = format!("%{}%", escape_like(query));
        let rows = sqlx::query_as::<_, (i64, i32, i64, Option<String>, String, String)>(
            r#"
            SELECT chat_id, message_id, user_id, username, message_text, created_at
            FROM message_cache
            WHERE chat_id = ? AND message_text LIKE ? ESCAPE '\'
            ORDER BY message_id DESC
            LIMIT ?
            "#,
        )
        .bind(chat_id)
        .bind(pattern)
        .bind(limit.clamp(1, 20))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(chat_id, message_id, user_id, username, message_text, created_at)| {
                    CachedMessage {
                        chat_id,
                        message_id,
                        user_id,
                        username: username.unwrap_or_default(),
                        message_text,
                        created_at,
                    }
                },
            )
            .collect())
    }

    /// 最近 `limit` 条群消息（**含未被触发的**），按 message_id 正序返回。
    ///
    /// 与 `conversation_messages` 不同：后者只记录被触发的对话轮，本表缓存群内所有消息，
    /// 因此可用于补全"用户没 @ 机器人时说的话"这段上下文。
    pub async fn recent_messages(&self, chat_id: i64, limit: u32) -> Result<Vec<CachedMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let rows = sqlx::query_as::<_, (i64, i32, i64, Option<String>, String, String)>(
            r#"
            SELECT chat_id, message_id, user_id, username, message_text, created_at
            FROM message_cache
            WHERE chat_id = ?
            ORDER BY message_id DESC
            LIMIT ?
            "#,
        )
        .bind(chat_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let mut out: Vec<CachedMessage> = rows
            .into_iter()
            .map(
                |(chat_id, message_id, user_id, username, message_text, created_at)| CachedMessage {
                    chat_id,
                    message_id,
                    user_id,
                    username: username.unwrap_or_default(),
                    message_text,
                    created_at,
                },
            )
            .collect();
        out.reverse();
        Ok(out)
    }

    pub async fn prune(&self, chat_id: i64, keep: u32) -> Result<u64> {
        let result = sqlx::query(
            r#"
            DELETE FROM message_cache
            WHERE chat_id = ? AND message_id NOT IN (
                SELECT message_id FROM message_cache
                WHERE chat_id = ?
                ORDER BY message_id DESC LIMIT ?
            )
            "#,
        )
        .bind(chat_id)
        .bind(chat_id)
        .bind(keep.max(1))
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// 精确解析 Bot 已在本群见过的用户名；同时查询短缓存与较长的 RAG 原文索引。
    pub async fn find_members_by_username(
        &self,
        chat_id: i64,
        username: &str,
    ) -> Result<Vec<KnownGroupMember>> {
        let username = username.trim().trim_start_matches('@');
        if username.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query_as::<_, (i64, String, String)>(
            r#"
            SELECT user_id, username, MAX(created_at) AS last_seen
            FROM (
                SELECT chat_id, user_id, username, created_at FROM message_cache
                UNION ALL
                SELECT chat_id, user_id, username, created_at FROM rag_chunks
            )
            WHERE chat_id = ? AND user_id > 0
              AND lower(ltrim(username, '@')) = lower(?)
            GROUP BY user_id, username
            ORDER BY last_seen DESC
            "#,
        )
        .bind(chat_id)
        .bind(username)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(user_id, username, last_seen)| KnownGroupMember {
                user_id,
                username,
                last_seen,
            })
            .collect())
    }
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect_main;
    use crate::pool::in_memory_main_url;

    #[tokio::test]
    async fn append_search_and_prune_are_chat_scoped() {
        let pool = connect_main(&in_memory_main_url("message_cache_test"))
            .await
            .expect("pool");
        let store = MessageCacheStore::new(pool);
        store
            .append(-1, 1, 10, "alice", "Rust 所有权")
            .await
            .expect("append");
        store
            .append(-1, 2, 11, "bob", "Rust 异步")
            .await
            .expect("append");
        store
            .append(-2, 1, 12, "eve", "Rust 不应跨群出现")
            .await
            .expect("append");

        let found = store.search(-1, "Rust", 10).await.expect("search");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].user_id, 11);
        assert!(store.search(-1, "%", 10).await.expect("escaped").is_empty());
        let alice = store
            .find_members_by_username(-1, "@ALICE")
            .await
            .expect("resolve alice");
        assert_eq!(alice.len(), 1);
        assert_eq!(alice[0].user_id, 10);
        assert!(store
            .find_members_by_username(-2, "alice")
            .await
            .expect("chat isolation")
            .is_empty());

        store.prune(-1, 1).await.expect("prune");
        let found = store.search(-1, "Rust", 10).await.expect("search");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].message_id, 2);
    }
}
