use anyhow::{Context, Result};
use rmiobot_config::AppConfig;
use rmiobot_ml::{EmbeddingModel, RemoteEmbeddingModel, TurboVectorIndex};
use rmiobot_storage::{RagChunk, RagSearchFilter, RagStore};
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

pub struct RagRuntime {
    store: RagStore,
    embeddings: Arc<dyn EmbeddingModel>,
    turbo: Option<TurboVectorIndex>,
    backend: String,
    sqlite_vec_fallback: bool,
    top_k: usize,
    max_messages_per_chat: u32,
    worker_interval: Duration,
}

impl RagRuntime {
    pub async fn build(config: &AppConfig, pool: SqlitePool) -> Result<Option<Arc<Self>>> {
        if !config.rag.enabled {
            return Ok(None);
        }
        let embeddings = Arc::new(
            RemoteEmbeddingModel::from_config(&config.agent, &config.ml.embeddings)
                .context("初始化 embedding provider 失败")?,
        );
        let store = RagStore::prepare(pool, embeddings.dimension(), embeddings.model_id())
            .await
            .context("初始化 RAG SQLite 存储失败")?;
        let backfilled = store.backfill_message_cache().await?;
        let turbo = if config.rag.backend == "turbovec" {
            Some(TurboVectorIndex::new(
                embeddings.dimension(),
                config.rag.turbovec_bit_width,
                &config.rag.turbovec_index_path,
            )?)
        } else {
            None
        };
        let runtime = Arc::new(Self {
            store,
            embeddings,
            turbo,
            backend: config.rag.backend.clone(),
            sqlite_vec_fallback: config.rag.sqlite_vec_fallback,
            top_k: config.rag.top_k.max(1) as usize,
            max_messages_per_chat: config.rag.max_messages_per_chat.max(1),
            worker_interval: Duration::from_millis(config.rag.worker_interval_ms.max(250)),
        });
        if let Some(turbo) = &runtime.turbo {
            let ready = runtime.store.ready_vectors().await?;
            turbo.rebuild(ready).await?;
        }
        info!(
            backend = %runtime.backend,
            model_id = %runtime.embeddings.model_id(),
            dimension = runtime.embeddings.dimension(),
            backfilled,
            "RAG 检索运行时已初始化"
        );
        runtime.spawn_worker();
        Ok(Some(runtime))
    }

    pub async fn index_message(
        &self,
        chat_id: i64,
        message_id: i32,
        user_id: i64,
        username: &str,
        message_text: &str,
    ) -> Result<()> {
        self.store
            .upsert_message(chat_id, message_id, user_id, username, message_text)
            .await?;
        if message_id.rem_euclid(50) == 0 {
            let removed = self
                .store
                .prune(chat_id, self.max_messages_per_chat)
                .await?;
            if let Some(turbo) = &self.turbo {
                turbo.remove(removed).await?;
            }
        }
        Ok(())
    }

    pub fn backend_name(&self) -> &str {
        &self.backend
    }

    pub async fn search(
        &self,
        chat_id: i64,
        query: &str,
        filter: &RagSearchFilter,
        requested: usize,
        offset: usize,
    ) -> Vec<RagChunk> {
        let limit = requested.clamp(1, 20).min(self.top_k);
        if query.trim().is_empty() {
            return self
                .store
                .list_messages(chat_id, filter, limit, offset)
                .await
                .unwrap_or_else(|error| {
                    warn!(?error, chat_id, "按条件读取群历史失败");
                    Vec::new()
                });
        }
        let candidate_limit = limit.saturating_add(offset).max(limit);
        let lexical = match self
            .store
            .keyword_search(chat_id, query, filter, candidate_limit.saturating_mul(3))
            .await
        {
            Ok(results) => results,
            Err(error) => {
                warn!(?error, chat_id, "RAG FTS5 检索失败");
                Vec::new()
            }
        };

        let query_vector = match self.embeddings.embed_query(query).await {
            Ok(vector) => Some(vector),
            Err(error) => {
                warn!(?error, chat_id, "RAG query embedding 失败，回退关键词检索");
                None
            }
        };
        let dense = match query_vector {
            Some(vector) => {
                self.dense_search(chat_id, vector, filter, candidate_limit.saturating_mul(3))
                    .await
            }
            None => Vec::new(),
        };

        let mut scores: HashMap<i64, f32> = HashMap::new();
        for (rank, hit) in lexical.iter().enumerate() {
            *scores.entry(hit.chunk.id).or_default() += reciprocal_rank(rank, 1.0);
        }
        for (rank, (id, _score)) in dense.iter().enumerate() {
            *scores.entry(*id).or_default() += reciprocal_rank(rank, 1.5);
        }
        let mut ranked: Vec<(i64, f32)> = scores.into_iter().collect();
        ranked.sort_by(|left, right| {
            right
                .1
                .total_cmp(&left.1)
                .then_with(|| right.0.cmp(&left.0))
        });
        ranked.truncate(candidate_limit);
        let ranked: Vec<_> = ranked.into_iter().skip(offset).take(limit).collect();
        let ids: Vec<i64> = ranked.iter().map(|(id, _)| *id).collect();
        let chunks = match self.store.fetch_by_ids(chat_id, &ids).await {
            Ok(chunks) => chunks,
            Err(error) => {
                warn!(?error, chat_id, "读取 RAG 命中文本失败");
                return Vec::new();
            }
        };
        ranked
            .into_iter()
            .filter_map(|(id, _)| chunks.get(&id).cloned())
            .collect()
    }

    async fn dense_search(
        &self,
        chat_id: i64,
        query: Vec<f32>,
        filter: &RagSearchFilter,
        limit: usize,
    ) -> Vec<(i64, f32)> {
        let allowed = match self.store.allowed_ids(chat_id, filter).await {
            Ok(ids) => ids,
            Err(error) => {
                warn!(?error, chat_id, "读取群历史过滤范围失败");
                return Vec::new();
            }
        };
        let has_allowed = !allowed.is_empty();
        if !has_allowed {
            return Vec::new();
        }
        if let Some(turbo) = &self.turbo {
            match turbo.search(query.clone(), allowed.clone(), limit).await {
                Ok(results) if !results.is_empty() => {
                    return results
                        .into_iter()
                        .filter_map(|(id, score)| i64::try_from(id).ok().map(|id| (id, score)))
                        .collect();
                }
                Ok(_) => {
                    warn!(chat_id, "TurboVec 索引为空或尚未同步");
                    if !self.sqlite_vec_fallback {
                        return Vec::new();
                    }
                }
                Err(error) => {
                    warn!(?error, chat_id, "TurboVec 检索失败");
                    if !self.sqlite_vec_fallback {
                        return Vec::new();
                    }
                }
            }
        }
        match self
            .store
            .vector_search(chat_id, &query, self.max_messages_per_chat as usize)
            .await
        {
            Ok(results) => {
                let allowed: std::collections::HashSet<u64> = allowed.into_iter().collect();
                results
                    .into_iter()
                    .filter(|(id, _)| u64::try_from(*id).is_ok_and(|id| allowed.contains(&id)))
                    .take(limit)
                    .collect()
            }
            Err(error) => {
                warn!(?error, chat_id, "sqlite-vec 检索失败");
                Vec::new()
            }
        }
    }

    fn spawn_worker(self: &Arc<Self>) {
        let runtime = Arc::clone(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(runtime.worker_interval);
            loop {
                interval.tick().await;
                if let Err(error) = runtime.process_pending_once().await {
                    warn!(?error, "RAG embedding 后台任务失败");
                }
            }
        });
    }

    async fn process_pending_once(&self) -> Result<()> {
        let pending = self.store.pending(32).await?;
        if pending.is_empty() {
            return Ok(());
        }
        let texts: Vec<String> = pending
            .iter()
            .map(|chunk| chunk.message_text.clone())
            .collect();
        let vectors = match self.embeddings.embed_documents(&texts).await {
            Ok(vectors) => vectors,
            Err(error) => {
                let ids: Vec<i64> = pending.iter().map(|chunk| chunk.id).collect();
                self.store.mark_failed(&ids, &error.to_string()).await?;
                return Err(error);
            }
        };
        let entries: Vec<(RagChunk, Vec<f32>)> = pending.into_iter().zip(vectors).collect();
        self.store
            .store_embeddings(self.embeddings.model_id(), &entries)
            .await?;
        debug!(count = entries.len(), "RAG embedding 批次已写入");
        if let Some(turbo) = &self.turbo {
            let turbo_entries = entries
                .into_iter()
                .filter_map(|(chunk, vector)| u64::try_from(chunk.id).ok().map(|id| (id, vector)))
                .collect();
            if let Err(error) = turbo.upsert(turbo_entries).await {
                warn!(?error, "更新 TurboVec 失败；查询将回退 sqlite-vec");
                match self.store.ready_vectors().await {
                    Ok(ready) => {
                        if let Err(rebuild_error) = turbo.rebuild(ready).await {
                            warn!(?rebuild_error, "重建 TurboVec 索引失败");
                        }
                    }
                    Err(read_error) => warn!(?read_error, "读取 TurboVec 重建数据失败"),
                }
            }
        }
        Ok(())
    }
}

fn reciprocal_rank(rank: usize, weight: f32) -> f32 {
    weight / (60.0 + rank as f32 + 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weighted_rrf_prefers_dense_matches() {
        assert!(reciprocal_rank(0, 1.5) > reciprocal_rank(0, 1.0));
        assert!(reciprocal_rank(0, 1.0) > reciprocal_rank(10, 1.0));
    }
}
