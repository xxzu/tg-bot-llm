use anyhow::Result;
use sqlx::SqlitePool;

type StickerRow = (String, Option<String>, Option<String>, Option<String>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedSticker {
    pub file_id: String,
    pub emoji: Option<String>,
    pub set_name: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone)]
pub struct MediaLearningStore {
    pool: SqlitePool,
}

impl MediaLearningStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 原子声明某用户在某群的第一张图片；并发到达时也只有一次返回 true。
    pub async fn claim_first_group_photo(&self, chat_id: i64, user_id: i64) -> Result<bool> {
        let result = sqlx::query(
            "INSERT OR IGNORE INTO group_user_media_state (chat_id, user_id) VALUES (?, ?)",
        )
        .bind(chat_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn observe_sticker(
        &self,
        chat_id: i64,
        file_unique_id: &str,
        file_id: &str,
        emoji: Option<&str>,
        set_name: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO chat_stickers (chat_id, file_unique_id, file_id, emoji, set_name)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(chat_id, file_unique_id) DO UPDATE SET
                file_id = excluded.file_id,
                emoji = COALESCE(excluded.emoji, chat_stickers.emoji),
                set_name = COALESCE(excluded.set_name, chat_stickers.set_name),
                last_seen_at = datetime('now')
            "#,
        )
        .bind(chat_id)
        .bind(file_unique_id)
        .bind(file_id)
        .bind(emoji)
        .bind(set_name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn describe_sticker(
        &self,
        chat_id: i64,
        file_unique_id: &str,
        description: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE chat_stickers SET description = ?, last_seen_at = datetime('now') WHERE chat_id = ? AND file_unique_id = ?",
        )
        .bind(description.trim())
        .bind(chat_id)
        .bind(file_unique_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn find_sticker(&self, chat_id: i64, query: &str) -> Result<Option<LearnedSticker>> {
        let query = query.trim();
        let row: Option<StickerRow> = if query.is_empty() {
            sqlx::query_as(
                "SELECT file_id, emoji, set_name, description FROM chat_stickers WHERE chat_id = ? ORDER BY last_seen_at DESC LIMIT 1",
            )
            .bind(chat_id)
            .fetch_optional(&self.pool)
            .await?
        } else {
            let pattern = format!("%{}%", query.replace('%', "\\%").replace('_', "\\_"));
            sqlx::query_as(
                r#"
                SELECT file_id, emoji, set_name, description FROM chat_stickers
                WHERE chat_id = ? AND (
                    emoji LIKE ? ESCAPE '\' OR set_name LIKE ? ESCAPE '\' OR description LIKE ? ESCAPE '\'
                )
                ORDER BY CASE WHEN emoji = ? THEN 0 ELSE 1 END, last_seen_at DESC
                LIMIT 1
                "#,
            )
            .bind(chat_id)
            .bind(&pattern)
            .bind(&pattern)
            .bind(&pattern)
            .bind(query)
            .fetch_optional(&self.pool)
            .await?
        };
        Ok(
            row.map(|(file_id, emoji, set_name, description)| LearnedSticker {
                file_id,
                emoji,
                set_name,
                description,
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect_main;
    use crate::pool::in_memory_main_url;

    #[tokio::test]
    async fn first_photo_claim_is_scoped_and_atomic() {
        let pool = connect_main(&in_memory_main_url("media_first"))
            .await
            .expect("connect");
        let store = MediaLearningStore::new(pool);
        assert!(store.claim_first_group_photo(-1, 10).await.expect("first"));
        assert!(!store.claim_first_group_photo(-1, 10).await.expect("second"));
        assert!(store
            .claim_first_group_photo(-2, 10)
            .await
            .expect("other chat"));
    }

    #[tokio::test]
    async fn stickers_are_searched_only_inside_current_chat() {
        let pool = connect_main(&in_memory_main_url("media_sticker"))
            .await
            .expect("connect");
        let store = MediaLearningStore::new(pool);
        store
            .observe_sticker(-1, "u1", "f1", Some("😂"), Some("funny"))
            .await
            .expect("observe");
        store
            .describe_sticker(-1, "u1", "开心大笑")
            .await
            .expect("describe");
        assert_eq!(
            store
                .find_sticker(-1, "开心")
                .await
                .expect("search")
                .expect("sticker")
                .file_id,
            "f1"
        );
        assert!(store
            .find_sticker(-2, "开心")
            .await
            .expect("other")
            .is_none());
    }
}
