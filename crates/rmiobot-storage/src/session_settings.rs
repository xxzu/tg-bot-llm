use anyhow::Result;
use sqlx::SqlitePool;

#[derive(Clone)]
pub struct SessionSettingsRepo {
    pool: SqlitePool,
}

impl SessionSettingsRepo {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn selected_model(&self, chat_id: i64) -> Result<Option<String>> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT selected_model FROM session_settings WHERE chat_id = ?")
                .bind(chat_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row
            .and_then(|(model,)| model)
            .filter(|model| !model.trim().is_empty()))
    }

    pub async fn set_selected_model(&self, chat_id: i64, model: &str) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO session_settings (chat_id, selected_model, updated_at)
            VALUES (?, ?, datetime('now'))
            ON CONFLICT(chat_id) DO UPDATE SET
                selected_model = excluded.selected_model,
                updated_at = datetime('now')
            "#,
        )
        .bind(chat_id)
        .bind(model)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn system_prompt(&self, chat_id: i64) -> Result<Option<String>> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT system_prompt FROM session_settings WHERE chat_id = ?")
                .bind(chat_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row
            .map(|(prompt,)| prompt)
            .filter(|prompt| !prompt.trim().is_empty()))
    }

    pub async fn set_system_prompt(&self, chat_id: i64, prompt: &str) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO session_settings (chat_id, system_prompt, updated_at)
            VALUES (?, ?, datetime('now'))
            ON CONFLICT(chat_id) DO UPDATE SET
                system_prompt = excluded.system_prompt,
                updated_at = datetime('now')
            "#,
        )
        .bind(chat_id)
        .bind(prompt)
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
    async fn selected_model_roundtrip() {
        let pool = connect_main(&in_memory_main_url("session_model"))
            .await
            .expect("connect");
        let repo = SessionSettingsRepo::new(pool);
        assert_eq!(repo.selected_model(7).await.expect("read"), None);
        repo.set_selected_model(7, "model-a").await.expect("write");
        assert_eq!(
            repo.selected_model(7).await.expect("read"),
            Some("model-a".into())
        );
    }
}
