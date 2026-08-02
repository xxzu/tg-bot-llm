use anyhow::{anyhow, Context, Result};
use sqlx::{Sqlite, SqlitePool, Transaction};
use std::collections::HashMap;

pub const RAG_STATUS_PENDING: &str = "pending";
pub const RAG_STATUS_READY: &str = "ready";
pub const RAG_STATUS_FAILED: &str = "failed";

#[derive(Debug, Clone)]
pub struct RagChunk {
    pub id: i64,
    pub chat_id: i64,
    pub message_id: i32,
    pub user_id: i64,
    pub username: String,
    pub message_text: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RagSearchFilter {
    pub user_id: Option<i64>,
    pub username: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RagSearchHit {
    pub chunk: RagChunk,
    pub score: f32,
}

#[derive(Clone)]
pub struct RagStore {
    pool: SqlitePool,
    dimension: usize,
}

impl RagStore {
    pub async fn prepare(pool: SqlitePool, dimension: usize, model_id: &str) -> Result<Self> {
        if dimension == 0 || !dimension.is_multiple_of(8) {
            return Err(anyhow!("RAG 向量维度必须是正的 8 的倍数"));
        }
        let store = Self { pool, dimension };
        store.ensure_vector_table(model_id).await?;
        Ok(store)
    }

    async fn ensure_vector_table(&self, model_id: &str) -> Result<()> {
        let current_dimension = self.meta("dimension").await?;
        let current_model = self.meta("model_id").await?;
        let incompatible = current_dimension.as_deref() != Some(&self.dimension.to_string())
            || current_model.as_deref() != Some(model_id);
        if incompatible {
            sqlx::query("DROP TABLE IF EXISTS rag_vectors")
                .execute(&self.pool)
                .await
                .context("删除旧 sqlite-vec 表失败")?;
            sqlx::query(
                "UPDATE rag_chunks SET embedding=NULL, embedding_model='', \
                 embedding_status='pending', embedding_error='', embedding_attempts=0, \
                 updated_at=datetime('now')",
            )
            .execute(&self.pool)
            .await
            .context("标记旧 embedding 待重建失败")?;
        }
        let create = format!(
            "CREATE VIRTUAL TABLE IF NOT EXISTS rag_vectors USING vec0(\
             embedding float[{}], chat_id integer partition key)",
            self.dimension
        );
        sqlx::query(&create)
            .execute(&self.pool)
            .await
            .context("创建 sqlite-vec 向量表失败")?;
        self.set_meta("dimension", &self.dimension.to_string())
            .await?;
        self.set_meta("model_id", model_id).await?;
        Ok(())
    }

    pub async fn backfill_message_cache(&self) -> Result<u64> {
        let result = sqlx::query(
            r#"
            INSERT INTO rag_chunks (
                chat_id, message_id, user_id, username, message_text
            )
            SELECT chat_id, message_id, user_id, COALESCE(username, ''), message_text
            FROM message_cache
            WHERE trim(message_text) <> ''
            ON CONFLICT(chat_id, message_id) DO UPDATE SET
                user_id=excluded.user_id,
                username=excluded.username,
                embedding=CASE
                    WHEN rag_chunks.message_text = excluded.message_text
                    THEN rag_chunks.embedding ELSE NULL END,
                embedding_model=CASE
                    WHEN rag_chunks.message_text = excluded.message_text
                    THEN rag_chunks.embedding_model ELSE '' END,
                embedding_status=CASE
                    WHEN rag_chunks.message_text = excluded.message_text
                    THEN rag_chunks.embedding_status ELSE 'pending' END,
                embedding_error=CASE
                    WHEN rag_chunks.message_text = excluded.message_text
                    THEN rag_chunks.embedding_error ELSE '' END,
                embedding_attempts=CASE
                    WHEN rag_chunks.message_text = excluded.message_text
                    THEN rag_chunks.embedding_attempts ELSE 0 END,
                message_text=excluded.message_text,
                updated_at=datetime('now')
            WHERE rag_chunks.user_id IS NOT excluded.user_id
               OR rag_chunks.username IS NOT excluded.username
               OR rag_chunks.message_text IS NOT excluded.message_text
            "#,
        )
        .execute(&self.pool)
        .await
        .context("从 message_cache 回填 RAG 数据失败")?;
        Ok(result.rows_affected())
    }

    pub async fn upsert_message(
        &self,
        chat_id: i64,
        message_id: i32,
        user_id: i64,
        username: &str,
        message_text: &str,
    ) -> Result<i64> {
        let text = message_text.trim();
        if text.is_empty() {
            return Err(anyhow!("不能索引空消息"));
        }
        sqlx::query(
            r#"
            INSERT INTO rag_chunks (
                chat_id, message_id, user_id, username, message_text
            ) VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(chat_id, message_id) DO UPDATE SET
                user_id=excluded.user_id,
                username=excluded.username,
                embedding=CASE
                    WHEN rag_chunks.message_text = excluded.message_text
                    THEN rag_chunks.embedding ELSE NULL END,
                embedding_model=CASE
                    WHEN rag_chunks.message_text = excluded.message_text
                    THEN rag_chunks.embedding_model ELSE '' END,
                embedding_status=CASE
                    WHEN rag_chunks.message_text = excluded.message_text
                    THEN rag_chunks.embedding_status ELSE 'pending' END,
                embedding_error=CASE
                    WHEN rag_chunks.message_text = excluded.message_text
                    THEN rag_chunks.embedding_error ELSE '' END,
                embedding_attempts=CASE
                    WHEN rag_chunks.message_text = excluded.message_text
                    THEN rag_chunks.embedding_attempts ELSE 0 END,
                message_text=excluded.message_text,
                updated_at=datetime('now')
            "#,
        )
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .bind(username)
        .bind(text)
        .execute(&self.pool)
        .await?;
        let (id,): (i64,) =
            sqlx::query_as("SELECT id FROM rag_chunks WHERE chat_id=? AND message_id=?")
                .bind(chat_id)
                .bind(message_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(id)
    }

    pub async fn pending(&self, limit: usize) -> Result<Vec<RagChunk>> {
        let rows = sqlx::query_as::<_, (i64, i64, i32, i64, String, String, String)>(
            r#"
            SELECT id, chat_id, message_id, user_id, username, message_text, created_at
            FROM rag_chunks
            WHERE embedding_status='pending'
               OR (
                    embedding_status='failed'
                    AND embedding_attempts < 5
                    AND updated_at <= datetime('now', '-60 seconds')
               )
            ORDER BY id
            LIMIT ?
            "#,
        )
        .bind(limit.max(1) as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(row_to_chunk).collect())
    }

    pub async fn store_embeddings(
        &self,
        model_id: &str,
        entries: &[(RagChunk, Vec<f32>)],
    ) -> Result<()> {
        let mut transaction = self.pool.begin().await?;
        for (chunk, vector) in entries {
            if vector.len() != self.dimension {
                return Err(anyhow!(
                    "embedding 维度不匹配: expected={} got={}",
                    self.dimension,
                    vector.len()
                ));
            }
            let bytes = encode_vector(vector);
            sqlx::query("DELETE FROM rag_vectors WHERE rowid=?")
                .bind(chunk.id)
                .execute(&mut *transaction)
                .await?;
            sqlx::query("INSERT INTO rag_vectors(rowid, embedding, chat_id) VALUES (?, ?, ?)")
                .bind(chunk.id)
                .bind(&bytes)
                .bind(chunk.chat_id)
                .execute(&mut *transaction)
                .await?;
            sqlx::query(
                "UPDATE rag_chunks SET embedding=?, embedding_model=?, \
                 embedding_status='ready', embedding_error='', embedding_attempts=0, \
                 updated_at=datetime('now') \
                 WHERE id=?",
            )
            .bind(bytes)
            .bind(model_id)
            .bind(chunk.id)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub async fn mark_failed(&self, ids: &[i64], error: &str) -> Result<()> {
        let message: String = error.chars().take(500).collect();
        for id in ids {
            sqlx::query(
                "UPDATE rag_chunks SET embedding_status='failed', embedding_error=?, \
                 embedding_attempts=embedding_attempts+1, updated_at=datetime('now') WHERE id=?",
            )
            .bind(&message)
            .bind(id)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    pub async fn keyword_search(
        &self,
        chat_id: i64,
        query: &str,
        filter: &RagSearchFilter,
        limit: usize,
    ) -> Result<Vec<RagSearchHit>> {
        let phrase = format!("\"{}\"", query.trim().replace('"', "\"\""));
        let rows = sqlx::query_as::<_, (i64, i64, i32, i64, String, String, String, f64)>(
            r#"
            SELECT c.id, c.chat_id, c.message_id, c.user_id, c.username,
                   c.message_text, c.created_at, bm25(rag_chunks_fts)
            FROM rag_chunks_fts
            JOIN rag_chunks c ON c.id = rag_chunks_fts.rowid
            WHERE rag_chunks_fts MATCH ? AND c.chat_id = ?
              AND (? IS NULL OR c.user_id = ?)
              AND (? IS NULL OR lower(c.username) = lower(?))
              AND (? IS NULL OR c.created_at >= ?)
              AND (? IS NULL OR c.created_at <= ?)
            ORDER BY bm25(rag_chunks_fts)
            LIMIT ?
            "#,
        )
        .bind(phrase)
        .bind(chat_id)
        .bind(filter.user_id)
        .bind(filter.user_id)
        .bind(filter.username.as_deref())
        .bind(filter.username.as_deref())
        .bind(filter.since.as_deref())
        .bind(filter.since.as_deref())
        .bind(filter.until.as_deref())
        .bind(filter.until.as_deref())
        .bind(limit.max(1) as i64)
        .fetch_all(&self.pool)
        .await;
        match rows {
            Ok(rows) if rows.is_empty() => self.like_search(chat_id, query, filter, limit).await,
            Ok(rows) => Ok(rows
                .into_iter()
                .enumerate()
                .map(|(rank, row)| RagSearchHit {
                    chunk: row_to_chunk((row.0, row.1, row.2, row.3, row.4, row.5, row.6)),
                    score: reciprocal_rank(rank),
                })
                .collect()),
            Err(_) => self.like_search(chat_id, query, filter, limit).await,
        }
    }

    async fn like_search(
        &self,
        chat_id: i64,
        query: &str,
        filter: &RagSearchFilter,
        limit: usize,
    ) -> Result<Vec<RagSearchHit>> {
        let pattern = format!("%{}%", escape_like(query.trim()));
        let rows = sqlx::query_as::<_, (i64, i64, i32, i64, String, String, String)>(
            r#"
            SELECT id, chat_id, message_id, user_id, username, message_text, created_at
            FROM rag_chunks
            WHERE chat_id=? AND message_text LIKE ? ESCAPE '\'
              AND (? IS NULL OR user_id = ?)
              AND (? IS NULL OR lower(username) = lower(?))
              AND (? IS NULL OR created_at >= ?)
              AND (? IS NULL OR created_at <= ?)
            ORDER BY message_id DESC LIMIT ?
            "#,
        )
        .bind(chat_id)
        .bind(pattern)
        .bind(filter.user_id)
        .bind(filter.user_id)
        .bind(filter.username.as_deref())
        .bind(filter.username.as_deref())
        .bind(filter.since.as_deref())
        .bind(filter.since.as_deref())
        .bind(filter.until.as_deref())
        .bind(filter.until.as_deref())
        .bind(limit.max(1) as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .enumerate()
            .map(|(rank, row)| RagSearchHit {
                chunk: row_to_chunk(row),
                score: reciprocal_rank(rank),
            })
            .collect())
    }

    pub async fn vector_search(
        &self,
        chat_id: i64,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<(i64, f32)>> {
        if query.len() != self.dimension {
            return Err(anyhow!("sqlite-vec 查询向量维度不匹配"));
        }
        let rows = sqlx::query_as::<_, (i64, f64)>(
            r#"
            SELECT rowid, distance
            FROM rag_vectors
            WHERE embedding MATCH ? AND k = ? AND chat_id = ?
            ORDER BY distance
            "#,
        )
        .bind(encode_vector(query))
        .bind(limit.max(1) as i64)
        .bind(chat_id)
        .fetch_all(&self.pool)
        .await
        .context("sqlite-vec 查询失败")?;
        Ok(rows
            .into_iter()
            .map(|(id, distance)| (id, 1.0 / (1.0 + distance as f32)))
            .collect())
    }

    pub async fn ready_vectors(&self) -> Result<Vec<(u64, Vec<f32>)>> {
        let rows = sqlx::query_as::<_, (i64, Vec<u8>)>(
            "SELECT id, embedding FROM rag_chunks \
             WHERE embedding_status='ready' AND embedding IS NOT NULL ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(id, bytes)| {
                let id = u64::try_from(id).context("RAG chunk id 不能转为 u64")?;
                Ok((id, decode_vector(&bytes, self.dimension)?))
            })
            .collect()
    }

    pub async fn allowed_ids(&self, chat_id: i64, filter: &RagSearchFilter) -> Result<Vec<u64>> {
        let rows: Vec<(i64,)> = sqlx::query_as(
            r#"
            SELECT id FROM rag_chunks
            WHERE chat_id=? AND embedding_status='ready'
              AND (? IS NULL OR user_id = ?)
              AND (? IS NULL OR lower(username) = lower(?))
              AND (? IS NULL OR created_at >= ?)
              AND (? IS NULL OR created_at <= ?)
            ORDER BY id
            "#,
        )
        .bind(chat_id)
        .bind(filter.user_id)
        .bind(filter.user_id)
        .bind(filter.username.as_deref())
        .bind(filter.username.as_deref())
        .bind(filter.since.as_deref())
        .bind(filter.since.as_deref())
        .bind(filter.until.as_deref())
        .bind(filter.until.as_deref())
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(id,)| u64::try_from(id).context("RAG chunk id 不能转为 u64"))
            .collect()
    }

    pub async fn list_messages(
        &self,
        chat_id: i64,
        filter: &RagSearchFilter,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<RagChunk>> {
        let rows = sqlx::query_as::<_, (i64, i64, i32, i64, String, String, String)>(
            r#"
            SELECT id, chat_id, message_id, user_id, username, message_text, created_at
            FROM rag_chunks
            WHERE chat_id=?
              AND (? IS NULL OR user_id = ?)
              AND (? IS NULL OR lower(username) = lower(?))
              AND (? IS NULL OR created_at >= ?)
              AND (? IS NULL OR created_at <= ?)
            ORDER BY message_id DESC
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(chat_id)
        .bind(filter.user_id)
        .bind(filter.user_id)
        .bind(filter.username.as_deref())
        .bind(filter.username.as_deref())
        .bind(filter.since.as_deref())
        .bind(filter.since.as_deref())
        .bind(filter.until.as_deref())
        .bind(filter.until.as_deref())
        .bind(limit.max(1) as i64)
        .bind(offset as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(row_to_chunk).collect())
    }

    pub async fn fetch_by_ids(&self, chat_id: i64, ids: &[i64]) -> Result<HashMap<i64, RagChunk>> {
        let mut chunks = HashMap::with_capacity(ids.len());
        for id in ids {
            let row = sqlx::query_as::<_, (i64, i64, i32, i64, String, String, String)>(
                "SELECT id, chat_id, message_id, user_id, username, message_text, created_at \
                 FROM rag_chunks WHERE id=? AND chat_id=?",
            )
            .bind(id)
            .bind(chat_id)
            .fetch_optional(&self.pool)
            .await?;
            if let Some(row) = row {
                chunks.insert(*id, row_to_chunk(row));
            }
        }
        Ok(chunks)
    }

    pub async fn prune(&self, chat_id: i64, keep: u32) -> Result<Vec<u64>> {
        let ids: Vec<(i64,)> = sqlx::query_as(
            r#"
            SELECT id FROM rag_chunks
            WHERE chat_id=? AND id NOT IN (
                SELECT id FROM rag_chunks WHERE chat_id=?
                ORDER BY message_id DESC LIMIT ?
            )
            "#,
        )
        .bind(chat_id)
        .bind(chat_id)
        .bind(keep.max(1) as i64)
        .fetch_all(&self.pool)
        .await?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut transaction = self.pool.begin().await?;
        for (id,) in &ids {
            delete_vector_and_chunk(&mut transaction, *id).await?;
        }
        transaction.commit().await?;
        ids.into_iter()
            .map(|(id,)| u64::try_from(id).context("RAG chunk id 不能转为 u64"))
            .collect()
    }

    async fn meta(&self, key: &str) -> Result<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as("SELECT value FROM rag_index_meta WHERE key=?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(value,)| value))
    }

    async fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO rag_index_meta(key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

async fn delete_vector_and_chunk(transaction: &mut Transaction<'_, Sqlite>, id: i64) -> Result<()> {
    sqlx::query("DELETE FROM rag_vectors WHERE rowid=?")
        .bind(id)
        .execute(&mut **transaction)
        .await?;
    sqlx::query("DELETE FROM rag_chunks WHERE id=?")
        .bind(id)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

fn row_to_chunk(row: (i64, i64, i32, i64, String, String, String)) -> RagChunk {
    RagChunk {
        id: row.0,
        chat_id: row.1,
        message_id: row.2,
        user_id: row.3,
        username: row.4,
        message_text: row.5,
        created_at: row.6,
    }
}

fn reciprocal_rank(rank: usize) -> f32 {
    1.0 / (60.0 + rank as f32 + 1.0)
}

fn encode_vector(vector: &[f32]) -> Vec<u8> {
    vector
        .iter()
        .flat_map(|value| value.to_ne_bytes())
        .collect()
}

fn decode_vector(bytes: &[u8], dimension: usize) -> Result<Vec<f32>> {
    if bytes.len() != dimension.saturating_mul(std::mem::size_of::<f32>()) {
        return Err(anyhow!("数据库中的 embedding BLOB 长度无效"));
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect())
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
    use crate::{connect_main, pool::in_memory_main_url};

    #[tokio::test]
    async fn rag_store_indexes_keywords_vectors_and_prunes() {
        let pool = connect_main(&in_memory_main_url("rag_store"))
            .await
            .expect("pool");
        let store = RagStore::prepare(pool, 8, "test-model")
            .await
            .expect("store");
        let first = store
            .upsert_message(-1, 1, 10, "alice", "Rust 异步所有权")
            .await
            .expect("upsert");
        let second = store
            .upsert_message(-1, 2, 11, "bob", "Telegram 群机器人")
            .await
            .expect("upsert");
        let pending = store.pending(10).await.expect("pending");
        assert_eq!(pending.len(), 2);
        let entries = pending
            .into_iter()
            .map(|chunk| {
                let vector = if chunk.id == first {
                    vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
                } else {
                    vec![0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
                };
                (chunk, vector)
            })
            .collect::<Vec<_>>();
        store
            .store_embeddings("test-model", &entries)
            .await
            .expect("embeddings");

        let keyword = store
            .keyword_search(-1, "异步", &RagSearchFilter::default(), 5)
            .await
            .expect("keyword");
        assert_eq!(keyword[0].chunk.id, first);
        let alice = RagSearchFilter {
            username: Some("ALICE".into()),
            ..RagSearchFilter::default()
        };
        assert_eq!(
            store
                .list_messages(-1, &alice, 5, 0)
                .await
                .expect("filtered list")[0]
                .id,
            first
        );
        assert!(store
            .keyword_search(-1, "机器人", &alice, 5)
            .await
            .expect("filtered keyword")
            .is_empty());
        assert_eq!(
            store.allowed_ids(-1, &alice).await.expect("allowed ids"),
            vec![first as u64]
        );
        let dense = store
            .vector_search(-1, &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 1)
            .await
            .expect("dense");
        assert_eq!(dense[0].0, first);

        let removed = store.prune(-1, 1).await.expect("prune");
        assert_eq!(removed, vec![first as u64]);
        assert!(store
            .fetch_by_ids(-1, &[first])
            .await
            .expect("fetch")
            .is_empty());
        assert!(!store
            .fetch_by_ids(-1, &[second])
            .await
            .expect("fetch")
            .is_empty());
    }

    #[tokio::test]
    async fn backfill_only_writes_new_or_changed_messages() {
        let pool = connect_main(&in_memory_main_url("rag_backfill"))
            .await
            .expect("pool");
        sqlx::query(
            "INSERT INTO message_cache(chat_id, message_id, user_id, username, message_text) \
             VALUES (-1, 1, 10, 'alice', 'first')",
        )
        .execute(&pool)
        .await
        .expect("cache insert");
        let store = RagStore::prepare(pool.clone(), 8, "test-model")
            .await
            .expect("store");
        assert_eq!(store.backfill_message_cache().await.expect("first"), 1);
        assert_eq!(store.backfill_message_cache().await.expect("unchanged"), 0);

        sqlx::query(
            "UPDATE message_cache SET message_text='changed' WHERE chat_id=-1 AND message_id=1",
        )
        .execute(&pool)
        .await
        .expect("cache update");
        assert_eq!(store.backfill_message_cache().await.expect("changed"), 1);
        let pending = store.pending(10).await.expect("pending");
        assert_eq!(pending[0].message_text, "changed");
    }
}
