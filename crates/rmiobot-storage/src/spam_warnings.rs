use anyhow::Result;
use sqlx::SqlitePool;

#[derive(Clone)]
pub struct SpamWarningsRepo {
    pool: SqlitePool,
}

impl SpamWarningsRepo {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn increment_warning(&self, chat_id: i64, user_id: i64) -> Result<u32> {
        sqlx::query(
            r#"
            INSERT INTO user_warnings (chat_id, user_id, warning_count, updated_at)
            VALUES (?, ?, 1, datetime('now'))
            ON CONFLICT(chat_id, user_id) DO UPDATE SET
                warning_count = warning_count + 1,
                updated_at = datetime('now')
            "#,
        )
        .bind(chat_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;

        let count: (i64,) = sqlx::query_as(
            "SELECT warning_count FROM user_warnings WHERE chat_id = ? AND user_id = ?",
        )
        .bind(chat_id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(count.0 as u32)
    }

    pub async fn get_warning_count(&self, chat_id: i64, user_id: i64) -> Result<u32> {
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT warning_count FROM user_warnings WHERE chat_id = ? AND user_id = ?",
        )
        .bind(chat_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.0 as u32).unwrap_or(0))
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
            INSERT INTO violations (chat_id, user_id, username, message_text, violation_type, action_taken)
            VALUES (?, ?, ?, ?, ?, ?)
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::{connect_main, in_memory_main_url};

    #[tokio::test]
    async fn warning_increments() {
        let url = in_memory_main_url("warnings_test");
        let pool = connect_main(&url).await.expect("connect");
        let repo = SpamWarningsRepo::new(pool);
        let n1 = repo.increment_warning(1, 2).await.expect("inc");
        let n2 = repo.increment_warning(1, 2).await.expect("inc");
        assert_eq!(n1, 1);
        assert_eq!(n2, 2);
    }
}
