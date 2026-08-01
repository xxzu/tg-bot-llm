use anyhow::Result;
use sqlx::SqlitePool;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredUser {
    pub user_id: i64,
    pub username: String,
    pub ignored_by: i64,
    pub ignored_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveBan {
    pub user_id: i64,
    pub username: String,
    pub reason: String,
    pub banned_by: i64,
    pub source: String,
    pub banned_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViolationStats {
    pub total: i64,
    pub spam: i64,
    pub scam: i64,
    pub porno: i64,
    pub gambling: i64,
    pub other: i64,
}

#[derive(Clone)]
pub struct ModerationRecordsRepo {
    pool: SqlitePool,
}

impl ModerationRecordsRepo {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn ignore_user(
        &self,
        chat_id: i64,
        user_id: i64,
        username: &str,
        ignored_by: i64,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO ignored_users (chat_id, user_id, username, ignored_by, ignored_at)
            VALUES (?, ?, ?, ?, datetime('now'))
            ON CONFLICT(chat_id, user_id) DO UPDATE SET
                username=excluded.username,
                ignored_by=excluded.ignored_by,
                ignored_at=excluded.ignored_at
            "#,
        )
        .bind(chat_id)
        .bind(user_id)
        .bind(username)
        .bind(ignored_by)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn unignore_user(&self, chat_id: i64, user_id: i64) -> Result<bool> {
        let result = sqlx::query("DELETE FROM ignored_users WHERE chat_id = ? AND user_id = ?")
            .bind(chat_id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn is_ignored(&self, chat_id: i64, user_id: i64) -> Result<bool> {
        let row: (i64,) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM ignored_users WHERE chat_id = ? AND user_id = ?)",
        )
        .bind(chat_id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0 != 0)
    }

    pub async fn list_ignored(&self, chat_id: i64) -> Result<Vec<IgnoredUser>> {
        Ok(sqlx::query_as::<_, (i64, String, i64, String)>(
            r#"
            SELECT user_id, username, ignored_by, ignored_at
            FROM ignored_users WHERE chat_id = ?
            ORDER BY ignored_at DESC
            "#,
        )
        .bind(chat_id)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|(user_id, username, ignored_by, ignored_at)| IgnoredUser {
            user_id,
            username,
            ignored_by,
            ignored_at,
        })
        .collect())
    }

    pub async fn record_ban(
        &self,
        chat_id: i64,
        user_id: i64,
        username: &str,
        reason: &str,
        banned_by: i64,
        source: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO moderation_bans (
                chat_id, user_id, username, reason, banned_by, source, banned_at, unbanned_at
            ) VALUES (?, ?, ?, ?, ?, ?, datetime('now'), NULL)
            ON CONFLICT(chat_id, user_id) DO UPDATE SET
                username=excluded.username,
                reason=excluded.reason,
                banned_by=excluded.banned_by,
                source=excluded.source,
                banned_at=excluded.banned_at,
                unbanned_at=NULL
            "#,
        )
        .bind(chat_id)
        .bind(user_id)
        .bind(username)
        .bind(reason)
        .bind(banned_by)
        .bind(source)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn record_unban(&self, chat_id: i64, user_id: i64) -> Result<bool> {
        let result = sqlx::query(
            r#"
            UPDATE moderation_bans SET unbanned_at=datetime('now')
            WHERE chat_id = ? AND user_id = ? AND unbanned_at IS NULL
            "#,
        )
        .bind(chat_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn list_active_bans(&self, chat_id: i64) -> Result<Vec<ActiveBan>> {
        Ok(
            sqlx::query_as::<_, (i64, String, String, i64, String, String)>(
                r#"
                SELECT user_id, username, reason, banned_by, source, banned_at
                FROM moderation_bans
                WHERE chat_id = ? AND unbanned_at IS NULL
                ORDER BY banned_at DESC
                "#,
            )
            .bind(chat_id)
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(
                |(user_id, username, reason, banned_by, source, banned_at)| ActiveBan {
                    user_id,
                    username,
                    reason,
                    banned_by,
                    source,
                    banned_at,
                },
            )
            .collect(),
        )
    }

    pub async fn record_violation(
        &self,
        chat_id: i64,
        user_id: i64,
        username: &str,
        message_text: &str,
        violation_type: &str,
        action_taken: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO violations (
                chat_id, user_id, username, message_text, violation_type, action_taken
            ) VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(chat_id)
        .bind(user_id)
        .bind(username)
        .bind(message_text)
        .bind(violation_type)
        .bind(action_taken)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn violation_stats(&self, chat_id: i64, days: u32) -> Result<ViolationStats> {
        let since = format!("-{} days", days.clamp(1, 30));
        let rows: Vec<(String, i64)> = sqlx::query_as(
            r#"
            SELECT lower(violation_type), COUNT(*)
            FROM violations
            WHERE chat_id = ? AND created_at >= datetime('now', ?)
            GROUP BY lower(violation_type)
            "#,
        )
        .bind(chat_id)
        .bind(since)
        .fetch_all(&self.pool)
        .await?;
        let mut stats = ViolationStats::default();
        for (kind, count) in rows {
            stats.total += count;
            match kind.as_str() {
                "spam" => stats.spam += count,
                "scam" => stats.scam += count,
                "porno" => stats.porno += count,
                "gambling" => stats.gambling += count,
                _ => stats.other += count,
            }
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::{connect_main, in_memory_main_url};

    #[tokio::test]
    async fn ignore_ban_and_stats_roundtrip() {
        let pool = connect_main(&in_memory_main_url("moderation_records"))
            .await
            .expect("connect");
        let repo = ModerationRecordsRepo::new(pool);

        repo.ignore_user(1, 2, "user", 9).await.expect("ignore");
        assert!(repo.is_ignored(1, 2).await.expect("is ignored"));
        assert_eq!(repo.list_ignored(1).await.expect("list").len(), 1);
        assert!(repo.unignore_user(1, 2).await.expect("unignore"));

        repo.record_ban(1, 2, "user", "spam", 9, "manual")
            .await
            .expect("ban");
        assert_eq!(repo.list_active_bans(1).await.expect("bans").len(), 1);
        assert!(repo.record_unban(1, 2).await.expect("unban"));

        repo.record_violation(1, 2, "user", "bad", "spam", "delete")
            .await
            .expect("violation");
        repo.record_violation(1, 3, "user2", "bad", "scam", "ban")
            .await
            .expect("violation");
        let stats = repo.violation_stats(1, 7).await.expect("stats");
        assert_eq!(stats.total, 2);
        assert_eq!(stats.spam, 1);
        assert_eq!(stats.scam, 1);
    }
}
