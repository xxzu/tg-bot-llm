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

/// 贴纸来源：群里被动收集（消息里出现过）。
pub const STICKER_SOURCE_COLLECTED: &str = "collected";
/// 贴纸来源：管理员用 `/导入表情包` 从 TG 表情包导入。
pub const STICKER_SOURCE_IMPORTED: &str = "imported";
/// 参与挑选的候选上限（CLIP top-N）。
pub const STICKER_CANDIDATE_LIMIT: usize = 8;
/// 排序后随机挑选的池子大小：既有变化，又不脱离语义最相关的几张。
pub const STICKER_PICK_POOL: usize = 3;
/// 「最近使用」列表长度。
pub const STICKER_RECENT_LIMIT: u32 = 5;
/// 相似度相差小于 1% 视为同等相关，此时才让使用次数（偏好）决定先后。
const STICKER_SIMILARITY_TIE: f32 = 0.01;
/// 不重发窗口上限，避免配置写错导致 `datetime('now', ...)` 溢出。
const STICKER_NO_REPEAT_HOURS_MAX: u64 = 24 * 30;

/// 导入一张贴纸所需的完整数据（图片向量已在 service 层算好）。
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedSticker {
    pub file_unique_id: String,
    pub file_id: String,
    pub emoji: Option<String>,
    pub set_name: Option<String>,
    pub description: String,
    /// 生成 `embedding` 的模型 ID；检索时按它过滤，必须与运行时一致。
    pub model_id: String,
    pub embedding: Vec<f32>,
}

/// 导入结果：真正写入 or 因 `file_unique_id` 已存在而跳过。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StickerImportOutcome {
    Inserted,
    SkippedExisting,
}

/// 语义候选：相似度 + 偏好计数 + 是否落在「不重发」窗口内。
#[derive(Debug, Clone, PartialEq)]
pub struct StickerCandidate {
    pub file_id: String,
    pub emoji: Option<String>,
    pub similarity: f32,
    pub use_count: i64,
    pub recently_sent: bool,
}

/// `/表情库` 里「最近用过」的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StickerUsageRow {
    pub file_id: String,
    pub emoji: Option<String>,
    pub use_count: i64,
    pub last_used_at: Option<String>,
}

/// `/表情库` 统计：总量、来源分布、最近使用。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StickerLibraryStats {
    pub total: u32,
    pub imported: u32,
    pub collected: u32,
    pub recent: Vec<StickerUsageRow>,
}

impl MediaLearningStore {
    /// 本群表情库是否已有同一 `file_id`（导入幂等用；不重复编码）。
    pub async fn sticker_exists(&self, chat_id: i64, file_id: &str) -> Result<bool> {
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT 1 FROM chat_stickers WHERE chat_id = ? AND file_id = ? LIMIT 1",
        )
        .bind(chat_id)
        .bind(file_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    /// 写入一张已编码的导入贴纸。已存在同 `file_unique_id` 时不覆盖。
    pub async fn import_sticker(
        &self,
        chat_id: i64,
        sticker: &ImportedSticker,
    ) -> Result<StickerImportOutcome> {
        if sticker.embedding.is_empty() || sticker.embedding.iter().any(|value| !value.is_finite())
        {
            return Err(anyhow!("导入贴纸的 embedding 无效"));
        }
        if sticker.description.trim().is_empty() {
            return Err(anyhow!("导入贴纸的语义描述不能为空"));
        }
        if sticker.model_id.trim().is_empty() {
            return Err(anyhow!("导入贴纸缺少 embedding 模型 ID"));
        }
        let result = sqlx::query(
            r#"
            INSERT INTO chat_stickers (
                chat_id, file_unique_id, file_id, emoji, set_name, description, source,
                embedding, embedding_model, embedding_dimension, embedding_status,
                embedding_error, embedding_attempts, embedding_updated_at, last_seen_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'ready', '', 0, datetime('now'), datetime('now'))
            ON CONFLICT(chat_id, file_unique_id) DO NOTHING
            "#,
        )
        .bind(chat_id)
        .bind(&sticker.file_unique_id)
        .bind(&sticker.file_id)
        .bind(&sticker.emoji)
        .bind(&sticker.set_name)
        .bind(sticker.description.trim())
        .bind(STICKER_SOURCE_IMPORTED)
        .bind(encode_vector(&sticker.embedding))
        .bind(sticker.model_id.trim())
        .bind(sticker.embedding.len() as i64)
        .execute(&self.pool)
        .await?;
        Ok(if result.rows_affected() == 1 {
            StickerImportOutcome::Inserted
        } else {
            StickerImportOutcome::SkippedExisting
        })
    }

    /// 本群表情库总量（导入 + 收集），用于上限保护。
    pub async fn library_count(&self, chat_id: i64) -> Result<u32> {
        let (count,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM chat_stickers WHERE chat_id = ?")
                .bind(chat_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    /// `/表情库`：总量、来源分布、最近使用的几张（只出数字，不发表情）。
    pub async fn library_stats(&self, chat_id: i64) -> Result<StickerLibraryStats> {
        let (total, imported, collected): (i64, i64, i64) = sqlx::query_as(
            r#"
            SELECT COUNT(*),
                   COALESCE(SUM(CASE WHEN source = 'imported' THEN 1 ELSE 0 END), 0),
                   COALESCE(SUM(CASE WHEN source = 'collected' THEN 1 ELSE 0 END), 0)
            FROM chat_stickers WHERE chat_id = ?
            "#,
        )
        .bind(chat_id)
        .fetch_one(&self.pool)
        .await?;
        let rows: Vec<(String, Option<String>, i64, Option<String>)> = sqlx::query_as(
            r#"
            SELECT file_id, emoji, use_count, last_used_at
            FROM chat_stickers
            WHERE chat_id = ? AND last_used_at IS NOT NULL
            ORDER BY last_used_at DESC, use_count DESC
            LIMIT ?
            "#,
        )
        .bind(chat_id)
        .bind(i64::from(STICKER_RECENT_LIMIT))
        .fetch_all(&self.pool)
        .await?;
        Ok(StickerLibraryStats {
            total: u32::try_from(total).unwrap_or(u32::MAX),
            imported: u32::try_from(imported).unwrap_or(u32::MAX),
            collected: u32::try_from(collected).unwrap_or(u32::MAX),
            recent: rows
                .into_iter()
                .map(
                    |(file_id, emoji, use_count, last_used_at)| StickerUsageRow {
                        file_id,
                        emoji,
                        use_count,
                        last_used_at,
                    },
                )
                .collect(),
        })
    }

    /// `/清表情库 confirm`：清空本群表情库与使用记录，返回删除的贴纸数量。
    pub async fn clear_library(&self, chat_id: i64) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM sticker_usage WHERE chat_id = ?")
            .bind(chat_id)
            .execute(&mut *tx)
            .await?;
        let result = sqlx::query("DELETE FROM chat_stickers WHERE chat_id = ?")
            .bind(chat_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected())
    }

    /// 记录一次成功发送：写入窗口记录并累加偏好计数。
    pub async fn record_sticker_sent(&self, chat_id: i64, file_id: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT INTO sticker_usage (chat_id, file_id) VALUES (?, ?)")
            .bind(chat_id)
            .bind(file_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE chat_stickers SET use_count = use_count + 1, last_used_at = datetime('now') \
             WHERE chat_id = ? AND file_id = ?",
        )
        .bind(chat_id)
        .bind(file_id)
        .execute(&mut *tx)
        .await?;
        // 窗口记录只服务「不重发」判断，超过一周的行没有意义，顺手回收。
        sqlx::query(
            "DELETE FROM sticker_usage WHERE chat_id = ? AND sent_at < datetime('now', '-7 days')",
        )
        .bind(chat_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 取 CLIP top-N 候选，并标注是否落在 `no_repeat_hours` 窗口内。
    ///
    /// `no_repeat_hours = 0` 表示不做不重发过滤。
    pub async fn semantic_candidates(
        &self,
        chat_id: i64,
        model_id: &str,
        query_embedding: &[f32],
        limit: usize,
        no_repeat_hours: u64,
    ) -> Result<Vec<StickerCandidate>> {
        if query_embedding.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let window = format!(
            "-{} hours",
            no_repeat_hours.min(STICKER_NO_REPEAT_HOURS_MAX)
        );
        let rows: Vec<(String, Option<String>, i64, Vec<u8>, i64)> = sqlx::query_as(
            r#"
            SELECT s.file_id, s.emoji, s.use_count, s.embedding,
                   EXISTS(
                       SELECT 1 FROM sticker_usage u
                       WHERE u.chat_id = s.chat_id AND u.file_id = s.file_id
                         AND u.sent_at > datetime('now', ?)
                   ) AS recently_sent
            FROM chat_stickers s
            WHERE s.chat_id = ? AND s.embedding_status = 'ready'
              AND s.embedding_model = ? AND s.embedding_dimension = ?
              AND s.embedding IS NOT NULL
              AND trim(COALESCE(s.description, '')) <> ''
            "#,
        )
        .bind(&window)
        .bind(chat_id)
        .bind(model_id)
        .bind(query_embedding.len() as i64)
        .fetch_all(&self.pool)
        .await?;

        let mut candidates: Vec<StickerCandidate> = rows
            .into_iter()
            .filter_map(|(file_id, emoji, use_count, bytes, recently_sent)| {
                let vector = decode_vector(&bytes, query_embedding.len())?;
                let similarity = vector
                    .iter()
                    .zip(query_embedding)
                    .map(|(left, right)| left * right)
                    .sum::<f32>();
                similarity.is_finite().then_some(StickerCandidate {
                    file_id,
                    emoji,
                    similarity,
                    use_count,
                    recently_sent: recently_sent != 0,
                })
            })
            .collect();
        candidates.sort_by(|left, right| {
            right
                .similarity
                .total_cmp(&left.similarity)
                .then_with(|| left.file_id.cmp(&right.file_id))
        });
        candidates.truncate(limit.max(1));
        Ok(candidates)
    }
}

/// 过滤掉「不重发窗口」内发过的候选，并按「语义优先、偏好次之」排序。
///
/// 相似度相差超过 1% 时只看相似度，避免 `use_count` 压过语义相关性；
/// 只有同等相关的候选之间，才让用得多的排前面。
pub fn available_candidates(candidates: &[StickerCandidate]) -> Vec<&StickerCandidate> {
    let mut ranked: Vec<&StickerCandidate> = candidates
        .iter()
        .filter(|candidate| !candidate.recently_sent && candidate.similarity.is_finite())
        .collect();
    ranked.sort_by(|left, right| {
        let left_bucket = (left.similarity / STICKER_SIMILARITY_TIE).round() as i64;
        let right_bucket = (right.similarity / STICKER_SIMILARITY_TIE).round() as i64;
        right_bucket
            .cmp(&left_bucket)
            .then_with(|| right.use_count.cmp(&left.use_count))
            .then_with(|| right.similarity.total_cmp(&left.similarity))
            .then_with(|| left.file_id.cmp(&right.file_id))
    });
    ranked
}

/// 从排名前 `STICKER_PICK_POOL` 的候选里按 `roll` 取一张。
///
/// 返回 `None` 表示窗口内都已发过（调用方应让模型改用文字）。
pub fn pick_sticker(candidates: &[StickerCandidate], roll: u64) -> Option<&StickerCandidate> {
    let ranked = available_candidates(candidates);
    if ranked.is_empty() {
        return None;
    }
    let pool = ranked.len().min(STICKER_PICK_POOL);
    let index = (roll % pool as u64) as usize;
    ranked.get(index).copied()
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

    fn imported_sticker(
        file_unique_id: &str,
        file_id: &str,
        embedding: Vec<f32>,
    ) -> ImportedSticker {
        ImportedSticker {
            file_unique_id: file_unique_id.to_string(),
            file_id: file_id.to_string(),
            emoji: Some("😂".to_string()),
            set_name: Some("CatHappy".to_string()),
            description: "Telegram 表情包；emoji=😂；set=CatHappy".to_string(),
            model_id: "embed-v1".to_string(),
            embedding,
        }
    }

    #[tokio::test]
    async fn imported_stickers_are_idempotent_by_file_unique_id() {
        let pool = connect_main(&in_memory_main_url("sticker_import_idempotent"))
            .await
            .expect("connect");
        let store = MediaLearningStore::new(pool);
        let sticker = imported_sticker("cat-1", "file-cat-1", vec![1.0, 0.0]);
        assert_eq!(
            store.import_sticker(-1, &sticker).await.expect("first"),
            StickerImportOutcome::Inserted
        );
        assert_eq!(
            store.import_sticker(-1, &sticker).await.expect("second"),
            StickerImportOutcome::SkippedExisting
        );
        assert_eq!(store.library_count(-1).await.expect("count"), 1);
        assert!(store
            .sticker_exists(-1, "file-cat-1")
            .await
            .expect("exists"));
        // 其它群独立计数，互不影响。
        assert_eq!(
            store
                .import_sticker(-2, &sticker)
                .await
                .expect("other chat"),
            StickerImportOutcome::Inserted
        );
        let stats = store.library_stats(-1).await.expect("stats");
        assert_eq!(stats.total, 1);
        assert_eq!(stats.imported, 1);
        assert_eq!(stats.collected, 0);
        assert_eq!(store.clear_library(-1).await.expect("clear"), 1);
        assert_eq!(store.library_count(-1).await.expect("after clear"), 0);
    }

    #[tokio::test]
    async fn no_repeat_window_hides_recently_sent_stickers() {
        let pool = connect_main(&in_memory_main_url("sticker_no_repeat"))
            .await
            .expect("connect");
        let store = MediaLearningStore::new(pool.clone());
        for (unique, file, embedding) in [
            ("cat-1", "file-cat-1", vec![1.0, 0.0]),
            ("cat-2", "file-cat-2", vec![0.99, 0.01]),
            ("cat-3", "file-cat-3", vec![0.0, 1.0]),
        ] {
            store
                .import_sticker(-1, &imported_sticker(unique, file, embedding))
                .await
                .expect("import");
        }

        let fresh = store
            .semantic_candidates(-1, "embed-v1", &[1.0, 0.0], 8, 24)
            .await
            .expect("candidates");
        assert_eq!(fresh.len(), 3);
        assert!(fresh.iter().all(|candidate| !candidate.recently_sent));
        assert_eq!(available_candidates(&fresh).len(), 3);

        store
            .record_sticker_sent(-1, "file-cat-1")
            .await
            .expect("sent 1");
        store
            .record_sticker_sent(-1, "file-cat-2")
            .await
            .expect("sent 2");
        let filtered = store
            .semantic_candidates(-1, "embed-v1", &[1.0, 0.0], 8, 24)
            .await
            .expect("candidates");
        let available = available_candidates(&filtered);
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].file_id, "file-cat-3");

        // 窗口内全部发过 → 没有可用候选，调用方改用文字。
        store
            .record_sticker_sent(-1, "file-cat-3")
            .await
            .expect("sent 3");
        let exhausted = store
            .semantic_candidates(-1, "embed-v1", &[1.0, 0.0], 8, 24)
            .await
            .expect("candidates");
        assert!(pick_sticker(&exhausted, 0).is_none());

        // 25 小时后窗口过期，同一批贴纸重新可用。
        sqlx::query("UPDATE sticker_usage SET sent_at = datetime('now', '-25 hours') WHERE chat_id = ?")
            .bind(-1)
            .execute(&pool)
            .await
            .expect("expire usage");
        let expired = store
            .semantic_candidates(-1, "embed-v1", &[1.0, 0.0], 8, 24)
            .await
            .expect("candidates");
        assert_eq!(available_candidates(&expired).len(), 3);
        // 使用次数已累加，偏好生效。
        let used = store
            .library_stats(-1)
            .await
            .expect("stats")
            .recent
            .into_iter()
            .find(|row| row.file_id == "file-cat-1")
            .expect("recent row");
        assert!(used.use_count >= 1);
    }

    #[test]
    fn preference_breaks_similarity_ties_only() {
        let candidates = vec![
            StickerCandidate {
                file_id: "low-use".to_string(),
                emoji: None,
                similarity: 0.80,
                use_count: 1,
                recently_sent: false,
            },
            StickerCandidate {
                file_id: "high-use".to_string(),
                emoji: None,
                similarity: 0.80,
                use_count: 9,
                recently_sent: false,
            },
            StickerCandidate {
                file_id: "semantic-best".to_string(),
                emoji: None,
                similarity: 0.95,
                use_count: 0,
                recently_sent: false,
            },
            StickerCandidate {
                file_id: "sent-before".to_string(),
                emoji: None,
                similarity: 0.99,
                use_count: 100,
                recently_sent: true,
            },
        ];
        let ranked = available_candidates(&candidates);
        assert_eq!(ranked.len(), 3, "窗口内发过的必须被过滤");
        assert_eq!(ranked[0].file_id, "semantic-best", "语义优先于偏好");
        assert_eq!(ranked[1].file_id, "high-use", "同等相似度下用得多的优先");
        assert_eq!(ranked[2].file_id, "low-use");
        assert_eq!(
            pick_sticker(&candidates, 0).map(|candidate| candidate.file_id.as_str()),
            Some("semantic-best")
        );
    }
}
