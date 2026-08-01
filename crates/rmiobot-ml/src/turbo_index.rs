use anyhow::{anyhow, Context, Result};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use turbovec::IdMapIndex;

#[derive(Clone)]
pub struct TurboVectorIndex {
    inner: Arc<RwLock<IdMapIndex>>,
    write_ops: Arc<Mutex<()>>,
    dimension: usize,
    bit_width: usize,
    path: PathBuf,
}

impl TurboVectorIndex {
    pub fn new(dimension: usize, bit_width: usize, path: impl Into<PathBuf>) -> Result<Self> {
        let index = IdMapIndex::new(dimension, bit_width)
            .map_err(|error| anyhow!("创建 TurboVec 索引失败: {error}"))?;
        Ok(Self {
            inner: Arc::new(RwLock::new(index)),
            write_ops: Arc::new(Mutex::new(())),
            dimension,
            bit_width,
            path: path.into(),
        })
    }

    pub async fn rebuild(&self, entries: Vec<(u64, Vec<f32>)>) -> Result<()> {
        let inner = Arc::clone(&self.inner);
        let write_ops = Arc::clone(&self.write_ops);
        let path = self.path.clone();
        let dimension = self.dimension;
        let bit_width = self.bit_width;
        tokio::task::spawn_blocking(move || {
            let _operation = write_ops
                .lock()
                .map_err(|_| anyhow!("TurboVec 写操作锁已中毒"))?;
            let mut next = IdMapIndex::new(dimension, bit_width)
                .map_err(|error| anyhow!("创建 TurboVec 索引失败: {error}"))?;
            if !entries.is_empty() {
                let mut ids = Vec::with_capacity(entries.len());
                let mut flat = Vec::with_capacity(entries.len().saturating_mul(dimension));
                for (id, vector) in entries {
                    validate_dimension(&vector, dimension)?;
                    ids.push(id);
                    flat.extend_from_slice(&vector);
                }
                next.add_with_ids_2d(&flat, dimension, &ids)
                    .map_err(|error| anyhow!("构建 TurboVec 索引失败: {error}"))?;
                next.prepare();
            }
            persist_atomic(&next, &path)?;
            let mut current = inner.write().map_err(|_| anyhow!("TurboVec 写锁已中毒"))?;
            *current = next;
            Ok(())
        })
        .await
        .context("TurboVec rebuild worker 异常")?
    }

    pub async fn upsert(&self, entries: Vec<(u64, Vec<f32>)>) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let inner = Arc::clone(&self.inner);
        let write_ops = Arc::clone(&self.write_ops);
        let path = self.path.clone();
        let dimension = self.dimension;
        tokio::task::spawn_blocking(move || {
            let _operation = write_ops
                .lock()
                .map_err(|_| anyhow!("TurboVec 写操作锁已中毒"))?;
            let mut ids = Vec::with_capacity(entries.len());
            let mut flat = Vec::with_capacity(entries.len().saturating_mul(dimension));
            for (id, vector) in entries {
                validate_dimension(&vector, dimension)?;
                ids.push(id);
                flat.extend_from_slice(&vector);
            }
            let mut index = inner.write().map_err(|_| anyhow!("TurboVec 写锁已中毒"))?;
            for id in &ids {
                index.remove(*id);
            }
            index
                .add_with_ids_2d(&flat, dimension, &ids)
                .map_err(|error| anyhow!("更新 TurboVec 索引失败: {error}"))?;
            index.prepare();
            persist_atomic(&index, &path)
        })
        .await
        .context("TurboVec upsert worker 异常")?
    }

    pub async fn remove(&self, ids: Vec<u64>) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let inner = Arc::clone(&self.inner);
        let write_ops = Arc::clone(&self.write_ops);
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let _operation = write_ops
                .lock()
                .map_err(|_| anyhow!("TurboVec 写操作锁已中毒"))?;
            let mut index = inner.write().map_err(|_| anyhow!("TurboVec 写锁已中毒"))?;
            for id in ids {
                index.remove(id);
            }
            persist_atomic(&index, &path)
        })
        .await
        .context("TurboVec remove worker 异常")?
    }

    pub async fn search(
        &self,
        query: Vec<f32>,
        allowed_ids: Vec<u64>,
        top_k: usize,
    ) -> Result<Vec<(u64, f32)>> {
        validate_dimension(&query, self.dimension)?;
        if allowed_ids.is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || {
            let index = inner.read().map_err(|_| anyhow!("TurboVec 读锁已中毒"))?;
            let allowed: Vec<u64> = allowed_ids
                .into_iter()
                .filter(|id| index.contains(*id))
                .collect();
            if allowed.is_empty() {
                return Ok(Vec::new());
            }
            let result_count = top_k.min(allowed.len());
            let (scores, ids) = index.search_with_allowlist(&query, result_count, Some(&allowed));
            Ok(ids.into_iter().zip(scores).collect())
        })
        .await
        .context("TurboVec search worker 异常")?
    }

    pub fn dimension(&self) -> usize {
        self.dimension
    }
}

fn validate_dimension(vector: &[f32], dimension: usize) -> Result<()> {
    if vector.len() != dimension {
        return Err(anyhow!(
            "TurboVec 维度不匹配: expected={dimension} got={}",
            vector.len()
        ));
    }
    if vector.iter().any(|value| !value.is_finite()) {
        return Err(anyhow!("TurboVec 输入包含非有限数值"));
    }
    Ok(())
}

fn persist_atomic(index: &IdMapIndex, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建 TurboVec 目录失败: {}", parent.display()))?;
    }
    let temp = path.with_extension("tvim.tmp");
    index
        .write(&temp)
        .with_context(|| format!("写入 TurboVec 临时索引失败: {}", temp.display()))?;
    File::open(&temp)
        .and_then(|file| file.sync_all())
        .with_context(|| format!("同步 TurboVec 临时索引失败: {}", temp.display()))?;
    std::fs::rename(&temp, path)
        .with_context(|| format!("替换 TurboVec 索引失败: {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rebuild_search_upsert_and_remove() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("test.tvim");
        let index = TurboVectorIndex::new(8, 4, &path).expect("index");
        index.rebuild(Vec::new()).await.expect("empty rebuild");
        assert!(path.exists());
        index
            .rebuild(vec![
                (1, vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
                (2, vec![0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            ])
            .await
            .expect("rebuild");
        let found = index
            .search(vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], vec![1, 2], 1)
            .await
            .expect("search");
        assert_eq!(found[0].0, 1);

        index
            .upsert(vec![(2, vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0])])
            .await
            .expect("upsert");
        index.remove(vec![1]).await.expect("remove");
        let found = index
            .search(vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], vec![1, 2], 2)
            .await
            .expect("search");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, 2);
    }
}
