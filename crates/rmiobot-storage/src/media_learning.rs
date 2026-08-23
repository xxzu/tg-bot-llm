use anyhow::{anyhow, Result};
use sqlx::SqlitePool;

type StickerRow = (String, Option<String>, Option<String>, Option<String>);
type StickerLearningRow = (i64, String, String, Option<String>, Option<String>);
type SemanticStickerRow = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Vec<u8>,
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedSticker {
    pub file_id: String,
    pub emoji: Option<String>,
    pub set_name: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StickerLearningCandidate {
    pub chat_id: i64,
    pub file_unique_id: String,
    pub file_id: String,
    pub emoji: Option<String>,
    pub set_name: Option<String>,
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

    /// 原子认领一次语义学习。已 ready 的同模型向量不会重复计算；卡死的 learning 可重试。
    pub async fn claim_sticker_learning(
        &self,
        chat_id: i64,
        file_unique_id: &str,
        model_id: &str,
        dimension: usize,
    ) -> Result<bool> {
        let result = sqlx::query(
            r#"
            UPDATE chat_stickers
            SET embedding_status = 'learning',
                embedding_model = ?,
                embedding_dimension = ?,
                embedding_error = '',
                embedding_attempts = embedding_attempts + 1,
                embedding_updated_at = datetime('now')
            WHERE chat_id = ? AND file_unique_id = ? AND (
                embedding_status IN ('pending', 'failed')
                OR embedding_model <> ?
                OR embedding_dimension <> ?
                OR (embedding IS NULL AND embedding_status <> 'learning')
                OR (
                    embedding_status = 'learning'
                    AND embedding_updated_at <= datetime('now', '-120 seconds')
                )
            )
            "#,
        )
        .bind(model_id)
        .bind(dimension as i64)
        .bind(chat_id)
        .bind(file_unique_id)
        .bind(model_id)
        .bind(dimension as i64)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// 返回需要由当前图文模型重新编码的贴纸。调用方仍须逐条执行
    /// `claim_sticker_learning`，以保证与实时消息学习互斥。
    pub async fn stickers_needing_learning(
        &self,
        model_id: &str,
        dimension: usize,
        limit: u32,
    ) -> Result<Vec<StickerLearningCandidate>> {
        let rows: Vec<StickerLearningRow> = sqlx::query_as(
            r#"
            SELECT chat_id, file_unique_id, file_id, emoji, set_name
            FROM chat_stickers
            WHERE embedding_status = 'pending'
               OR embedding_model <> ?
               OR embedding_dimension <> ?
               OR (embedding IS NULL AND embedding_status NOT IN ('failed', 'learning'))
            ORDER BY last_seen_at DESC
            LIMIT ?
            "#,
        )
        .bind(model_id)
        .bind(dimension as i64)
        .bind(i64::from(limit.max(1)))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(chat_id, file_unique_id, file_id, emoji, set_name)| StickerLearningCandidate {
                    chat_id,
                    file_unique_id,
                    file_id,
                    emoji,
                    set_name,
                },
            )
            .collect())
    }

    pub async fn complete_sticker_learning(
        &self,
        chat_id: i64,
        file_unique_id: &str,
        description: &str,
        model_id: &str,
        embedding: &[f32],
    ) -> Result<()> {
        if description.trim().is_empty() {
            return Err(anyhow!("表情包语义描述不能为空"));
        }
        if embedding.is_empty() || embedding.iter().any(|value| !value.is_finite()) {
            return Err(anyhow!("表情包 embedding 无效"));
        }
        let bytes = encode_vector(embedding);
        let result = sqlx::query(
            r#"
            UPDATE chat_stickers
            SET description = ?, embedding = ?, embedding_model = ?,
                embedding_dimension = ?, embedding_status = 'ready',
                embedding_error = '', embedding_updated_at = datetime('now'),
                last_seen_at = datetime('now')
            WHERE chat_id = ? AND file_unique_id = ?
            "#,
        )
        .bind(description.trim())
        .bind(bytes)
        .bind(model_id)
        .bind(embedding.len() as i64)
        .bind(chat_id)
        .bind(file_unique_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(anyhow!("待学习的表情包记录不存在"));
        }
        Ok(())
    }

    pub async fn fail_sticker_learning(
        &self,
        chat_id: i64,
        file_unique_id: &str,
        error: &str,
    ) -> Result<()> {
        let error: String = error.chars().take(500).collect();
        sqlx::query(
            r#"
            UPDATE chat_stickers
            SET embedding_status = 'failed', embedding_error = ?,
                embedding_updated_at = datetime('now')
            WHERE chat_id = ? AND file_unique_id = ?
            "#,
        )
        .bind(error)
        .bind(chat_id)
        .bind(file_unique_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn ready_sticker_count(
        &self,
        chat_id: i64,
        model_id: &str,
        dimension: usize,
    ) -> Result<u32> {
        let (count,): (i64,) = sqlx::query_as(
            r#"
            SELECT COUNT(*) FROM chat_stickers
            WHERE chat_id = ? AND embedding_status = 'ready'
              AND embedding_model = ? AND embedding_dimension = ?
              AND embedding IS NOT NULL AND trim(COALESCE(description, '')) <> ''
            "#,
        )
        .bind(chat_id)
        .bind(model_id)
        .bind(dimension as i64)
        .fetch_one(&self.pool)
        .await?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    pub async fn find_semantic_sticker(
        &self,
        chat_id: i64,
        model_id: &str,
        query_embedding: &[f32],
    ) -> Result<Option<LearnedSticker>> {
        let rows: Vec<SemanticStickerRow> = sqlx::query_as(
            r#"
            SELECT file_id, emoji, set_name, description, embedding
            FROM chat_stickers
            WHERE chat_id = ? AND embedding_status = 'ready'
              AND embedding_model = ? AND embedding_dimension = ?
              AND embedding IS NOT NULL AND trim(COALESCE(description, '')) <> ''
            "#,
        )
        .bind(chat_id)
        .bind(model_id)
        .bind(query_embedding.len() as i64)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .filter_map(|(file_id, emoji, set_name, description, bytes)| {
                let vector = decode_vector(&bytes, query_embedding.len())?;
                let score = vector
                    .iter()
                    .zip(query_embedding)
                    .map(|(left, right)| left * right)
                    .sum::<f32>();
                score.is_finite().then_some((
                    LearnedSticker {
                        file_id,
                        emoji,
                        set_name,
                        description,
                    },
                    score,
                ))
            })
            .max_by(|left, right| left.1.total_cmp(&right.1))
            .map(|(sticker, _)| sticker))
    }

    pub async fn learned_description(
        &self,
        chat_id: i64,
        file_unique_id: &str,
    ) -> Result<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as(
            r#"
            SELECT description FROM chat_stickers
            WHERE chat_id = ? AND file_unique_id = ? AND embedding_status = 'ready'
              AND trim(COALESCE(description, '')) <> ''
            "#,
        )
        .bind(chat_id)
        .bind(file_unique_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(description,)| description))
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

fn encode_vector(vector: &[f32]) -> Vec<u8> {
    vector
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn decode_vector(bytes: &[u8], dimension: usize) -> Option<Vec<f32>> {
    if bytes.len() != dimension.checked_mul(4)? {
        return None;
    }
    Some(
        bytes
            .chunks_exact(4)
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect(),
    )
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

    #[tokio::test]
    async fn semantic_learning_is_atomic_model_scoped_and_chat_scoped() {
        let pool = connect_main(&in_memory_main_url("media_sticker_semantic"))
            .await
            .expect("connect");
        let store = MediaLearningStore::new(pool);
        store
            .observe_sticker(-1, "happy", "happy-file", Some("😂"), Some("funny"))
            .await
            .expect("observe happy");
        store
            .observe_sticker(-1, "sad", "sad-file", Some("😭"), Some("sad"))
            .await
            .expect("observe sad");
        assert!(store
            .claim_sticker_learning(-1, "happy", "embed-v1", 2)
            .await
            .expect("claim"));
        assert!(!store
            .claim_sticker_learning(-1, "happy", "embed-v1", 2)
            .await
            .expect("duplicate claim"));
        store
            .complete_sticker_learning(-1, "happy", "开心大笑", "embed-v1", &[1.0, 0.0])
            .await
            .expect("complete happy");
        assert!(store
            .claim_sticker_learning(-1, "sad", "embed-v1", 2)
            .await
            .expect("claim sad"));
        store
            .complete_sticker_learning(-1, "sad", "伤心流泪", "embed-v1", &[0.0, 1.0])
            .await
            .expect("complete sad");

        assert_eq!(
            store
                .ready_sticker_count(-1, "embed-v1", 2)
                .await
                .expect("count"),
            2
        );
        assert_eq!(
            store
                .find_semantic_sticker(-1, "embed-v1", &[0.9, 0.1])
                .await
                .expect("search")
                .expect("match")
                .file_id,
            "happy-file"
        );
        assert!(store
            .find_semantic_sticker(-2, "embed-v1", &[0.9, 0.1])
            .await
            .expect("other chat")
            .is_none());
        assert_eq!(
            store
                .learned_description(-1, "happy")
                .await
                .expect("description")
                .as_deref(),
            Some("开心大笑")
        );
        assert_eq!(
            store
                .ready_sticker_count(-1, "embed-v2", 2)
                .await
                .expect("new model count"),
            0
        );
        assert!(store
            .claim_sticker_learning(-1, "happy", "embed-v2", 2)
            .await
            .expect("relearn for new model"));
    }

    #[tokio::test]
    async fn failed_semantic_learning_is_not_a_ready_candidate() {
        let pool = connect_main(&in_memory_main_url("media_sticker_failed"))
            .await
            .expect("connect");
        let store = MediaLearningStore::new(pool);
        store
            .observe_sticker(-1, "u1", "f1", Some("😂"), None)
            .await
            .expect("observe");
        assert!(store
            .claim_sticker_learning(-1, "u1", "embed-v1", 2)
            .await
            .expect("claim"));
        store
            .fail_sticker_learning(-1, "u1", "download timeout")
            .await
            .expect("fail");

        assert_eq!(
            store
                .ready_sticker_count(-1, "embed-v1", 2)
                .await
                .expect("count"),
            0
        );
        assert!(store
            .find_semantic_sticker(-1, "embed-v1", &[1.0, 0.0])
            .await
            .expect("search")
            .is_none());
    }

    #[tokio::test]
    async fn pending_and_other_model_stickers_are_listed_for_backfill() {
        let pool = connect_main(&in_memory_main_url("media_sticker_backfill"))
            .await
            .expect("connect");
        let store = MediaLearningStore::new(pool);
        store
            .observe_sticker(-1, "pending", "pending-file", Some("🙂"), None)
            .await
            .expect("pending");
        store
            .observe_sticker(-1, "ready", "ready-file", Some("😂"), None)
            .await
            .expect("ready");
        assert!(store
            .claim_sticker_learning(-1, "ready", "old-model", 2)
            .await
            .expect("claim"));
        store
            .complete_sticker_learning(-1, "ready", "旧向量", "old-model", &[1.0, 0.0])
            .await
            .expect("complete");

        let candidates = store
            .stickers_needing_learning("new-model", 4, 10)
            .await
            .expect("candidates");
        assert_eq!(candidates.len(), 2);
        assert!(candidates
            .iter()
            .any(|candidate| candidate.file_unique_id == "pending"));
        assert!(candidates
            .iter()
            .any(|candidate| candidate.file_unique_id == "ready"));
    }
}
