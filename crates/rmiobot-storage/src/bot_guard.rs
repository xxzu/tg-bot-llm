use anyhow::Result;
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

pub const STATUS_PENDING: &str = "pending";
pub const STATUS_MUTED: &str = "muted";
pub const STATUS_PROMOTED: &str = "promoted";
pub const STATUS_LEFT: &str = "left";
pub const STATUS_CLEARED: &str = "cleared";
pub const STATUS_FAILED: &str = "failed";

#[derive(Debug, Clone)]
pub struct BotGuardPendingRow {
    pub bot_id: i64,
    pub username: String,
    pub join_time: String,
    pub status: String,
}

#[derive(Clone)]
pub struct BotGuardRepo {
    pool: SqlitePool,
    whitelist_cache: Arc<RwLock<HashMap<i64, HashMap<i64, String>>>>,
}

impl BotGuardRepo {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            whitelist_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn load_whitelist_cache(&self) -> Result<()> {
        let rows: Vec<(i64, i64, Option<String>)> =
            sqlx::query_as("SELECT chat_id, bot_id, username FROM bot_guard_whitelist")
                .fetch_all(&self.pool)
                .await?;

        let mut cache = HashMap::new();
        for (chat_id, bot_id, username) in rows {
            cache
                .entry(chat_id)
                .or_insert_with(HashMap::new)
                .insert(bot_id, username.unwrap_or_else(|| bot_id.to_string()));
        }
        *self.whitelist_cache.write().await = cache;
        Ok(())
    }

    pub async fn list_whitelist(&self, chat_id: i64) -> HashMap<i64, String> {
        self.whitelist_cache
            .read()
            .await
            .get(&chat_id)
            .cloned()
            .unwrap_or_default()
    }

    pub async fn is_whitelisted(&self, chat_id: i64, bot_id: i64) -> bool {
        self.whitelist_cache
            .read()
            .await
            .get(&chat_id)
            .is_some_and(|m| m.contains_key(&bot_id))
    }

    pub async fn add_whitelist(
        &self,
        chat_id: i64,
        bot_id: i64,
        username: &str,
        added_by: i64,
    ) -> Result<()> {
        let name = if username.is_empty() {
            bot_id.to_string()
        } else {
            username.to_string()
        };
        sqlx::query(
            r#"
            INSERT INTO bot_guard_whitelist (chat_id, bot_id, username, added_by, added_at)
            VALUES (?, ?, ?, ?, datetime('now'))
            ON CONFLICT(chat_id, bot_id) DO UPDATE SET
                username = excluded.username,
                added_by = excluded.added_by
            "#,
        )
        .bind(chat_id)
        .bind(bot_id)
        .bind(&name)
        .bind(added_by)
        .execute(&self.pool)
        .await?;

        self.whitelist_cache
            .write()
            .await
            .entry(chat_id)
            .or_default()
            .insert(bot_id, name);
        Ok(())
    }

    pub async fn remove_whitelist(&self, chat_id: i64, bot_id: i64) -> Result<bool> {
        let existed = self.is_whitelisted(chat_id, bot_id).await;
        sqlx::query("DELETE FROM bot_guard_whitelist WHERE chat_id = ? AND bot_id = ?")
            .bind(chat_id)
            .bind(bot_id)
            .execute(&self.pool)
            .await?;
        if let Some(map) = self.whitelist_cache.write().await.get_mut(&chat_id) {
            map.remove(&bot_id);
        }
        Ok(existed)
    }

    pub async fn upsert_pending(
        &self,
        chat_id: i64,
        bot_id: i64,
        username: &str,
        due_time: f64,
    ) -> Result<()> {
        let name = if username.is_empty() {
            bot_id.to_string()
        } else {
            username.to_string()
        };
        sqlx::query(
            r#"
            INSERT INTO bot_guard_pending
                (chat_id, bot_id, username, join_time, due_time, status, updated_at)
            VALUES (?, ?, ?, datetime('now'), ?, ?, datetime('now'))
            ON CONFLICT(chat_id, bot_id) DO UPDATE SET
                username = excluded.username,
                join_time = excluded.join_time,
                due_time = excluded.due_time,
                status = excluded.status,
                updated_at = datetime('now')
            "#,
        )
        .bind(chat_id)
        .bind(bot_id)
        .bind(&name)
        .bind(due_time)
        .bind(STATUS_PENDING)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_status(&self, chat_id: i64, bot_id: i64) -> Result<Option<String>> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT status FROM bot_guard_pending WHERE chat_id = ? AND bot_id = ?")
                .bind(chat_id)
                .bind(bot_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|r| r.0))
    }

    pub async fn set_status(&self, chat_id: i64, bot_id: i64, status: &str) -> Result<()> {
        sqlx::query(
            "UPDATE bot_guard_pending SET status = ?, updated_at = datetime('now') WHERE chat_id = ? AND bot_id = ?",
        )
        .bind(status)
        .bind(chat_id)
        .bind(bot_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_pending_rows(&self, chat_id: i64) -> Result<Vec<BotGuardPendingRow>> {
        let rows: Vec<(i64, Option<String>, String, String)> = sqlx::query_as(
            "SELECT bot_id, username, join_time, status FROM bot_guard_pending WHERE chat_id = ? ORDER BY join_time DESC",
        )
        .bind(chat_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(bot_id, username, join_time, status)| BotGuardPendingRow {
                bot_id,
                username: username.unwrap_or_else(|| bot_id.to_string()),
                join_time,
                status,
            })
            .collect())
    }

    pub async fn list_pending_for_rearm(&self) -> Result<Vec<(i64, i64, f64)>> {
        let rows: Vec<(i64, i64, f64)> = sqlx::query_as(
            "SELECT chat_id, bot_id, due_time FROM bot_guard_pending WHERE status = ?",
        )
        .bind(STATUS_PENDING)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::{connect_main, in_memory_main_url};

    async fn test_repo(name: &str) -> BotGuardRepo {
        let url = in_memory_main_url(name);
        let pool = connect_main(&url).await.expect("connect");
        BotGuardRepo::new(pool)
    }

    #[tokio::test]
    async fn whitelist_roundtrip() {
        let repo = test_repo("bg_whitelist").await;
        repo.add_whitelist(100, 42, "testbot", 1)
            .await
            .expect("add");
        assert!(repo.is_whitelisted(100, 42).await);
        assert!(repo.remove_whitelist(100, 42).await.expect("remove"));
        assert!(!repo.is_whitelisted(100, 42).await);
    }

    #[tokio::test]
    async fn pending_status_flow() {
        let repo = test_repo("bg_pending").await;
        repo.upsert_pending(200, 99, "adbot", 1_700_000_000.0)
            .await
            .expect("upsert");
        assert_eq!(
            repo.get_status(200, 99).await.expect("get").as_deref(),
            Some(STATUS_PENDING)
        );
        repo.set_status(200, 99, STATUS_MUTED).await.expect("set");
        assert_eq!(
            repo.get_status(200, 99).await.expect("get").as_deref(),
            Some(STATUS_MUTED)
        );
    }

    #[tokio::test]
    async fn list_whitelist_returns_map() {
        let repo = test_repo("bg_list_wl").await;
        repo.add_whitelist(500, 7, "wlbot", 1).await.expect("add");
        let map = repo.list_whitelist(500).await;
        assert_eq!(map.get(&7).map(String::as_str), Some("wlbot"));
        assert!(repo.list_whitelist(999).await.is_empty());
    }

    #[tokio::test]
    async fn list_pending_rows_returns_entries() {
        let repo = test_repo("bg_list").await;
        repo.upsert_pending(300, 1, "b1", 1.0).await.expect("u1");
        repo.upsert_pending(300, 2, "b2", 2.0).await.expect("u2");
        let rows = repo.list_pending_rows(300).await.expect("list");
        assert_eq!(rows.len(), 2);
    }
}
