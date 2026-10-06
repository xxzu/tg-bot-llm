use anyhow::Result;
use sqlx::SqlitePool;

/// 机器人自身的长期笔记（只读）。
///
/// 与 `personal_memories`（关于用户的记忆）不同，本表记录的是**机器人自己的**
/// 经验、风格与边界。设计上**刻意不提供任何写入 API**：模型侧没有写工具、也没有
/// 写路径，只有运维/开发者通过 SQL 维护，因此不存在"自我修改"风险。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfMemoryEntry {
    pub memory_key: String,
    pub kind: String,
    pub content: String,
}

#[derive(Clone)]
pub struct SelfMemoryStore {
    pool: SqlitePool,
}

impl SelfMemoryStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 读取全部自我笔记（按 kind、更新时间倒序）。只读，无写入方法。
    pub async fn list(&self, limit: u32) -> Result<Vec<SelfMemoryEntry>> {
        let rows = sqlx::query_as::<_, (String, String, String)>(
            r#"
            SELECT memory_key, kind, content
            FROM self_memories
            ORDER BY kind ASC, updated_at DESC, id DESC
            LIMIT ?
            "#,
        )
        .bind(limit.max(1) as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(memory_key, kind, content)| SelfMemoryEntry {
                memory_key,
                kind,
                content,
            })
            .collect())
    }
}
