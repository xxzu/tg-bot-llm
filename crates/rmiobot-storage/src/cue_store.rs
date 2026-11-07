//! 接梗（cue）：群友教「有人说 A 你就接 B」，存下来，之后听到 A 时按约定接。
//!
//! - 按 `chat_id` 隔离，不跨群；
//! - 默认一年后过期，`purge_expired` 清理；
//! - `trigger_text` 至少 2 个字，用子串匹配，降低短词误命中。

use anyhow::{anyhow, Result};
use sqlx::SqlitePool;

/// 触发语最少字数（含 2）：单字触发几乎必然误命中。
pub const MIN_TRIGGER_CHARS: usize = 2;
/// 单条 cue 的默认有效期（天）：一年。
pub const DEFAULT_TTL_DAYS: i64 = 365;
/// 触发语最长字数，防止把整段话当触发语。
pub const MAX_TRIGGER_CHARS: usize = 32;
/// 接法最长字数，避免一条 cue 就污染 prompt。
pub const MAX_REPLY_CHARS: usize = 120;

type CueRow = (i64, i64, String, String, String, i64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    pub id: i64,
    pub chat_id: i64,
    pub trigger_text: String,
    pub reply_text: String,
    pub expires_at: String,
    pub hit_count: i64,
}

impl From<CueRow> for Cue {
    fn from((id, chat_id, trigger_text, reply_text, expires_at, hit_count): CueRow) -> Self {
        Self {
            id,
            chat_id,
            trigger_text,
            reply_text,
            expires_at,
            hit_count,
        }
    }
}

#[derive(Clone)]
pub struct CueStore {
    pool: SqlitePool,
}

impl CueStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 新增一条约定，返回 cue id。默认有效期一年。
    pub async fn add(&self, chat_id: i64, trigger: &str, reply: &str, by: i64) -> Result<i64> {
        let trigger = normalize(trigger);
        let reply = normalize(reply);
        let trigger_chars = trigger.chars().count();
        if trigger_chars < MIN_TRIGGER_CHARS {
            return Err(anyhow!("触发语至少 {MIN_TRIGGER_CHARS} 个字"));
        }
        if trigger_chars > MAX_TRIGGER_CHARS {
            return Err(anyhow!("触发语最多 {MAX_TRIGGER_CHARS} 个字"));
        }
        if reply.is_empty() {
            return Err(anyhow!("接法不能为空"));
        }
        if reply.chars().count() > MAX_REPLY_CHARS {
            return Err(anyhow!("接法最多 {MAX_REPLY_CHARS} 个字"));
        }
        let result = sqlx::query(
            r#"
            INSERT INTO cues (chat_id, trigger_text, reply_text, created_by, expires_at)
            VALUES (?, ?, ?, ?, datetime('now', ?))
            "#,
        )
        .bind(chat_id)
        .bind(&trigger)
        .bind(&reply)
        .bind(by)
        .bind(format!("+{DEFAULT_TTL_DAYS} days"))
        .execute(&self.pool)
        .await?;
        Ok(result.last_insert_rowid())
    }

    /// 本群所有未过期约定，按创建顺序。
    pub async fn list(&self, chat_id: i64) -> Result<Vec<Cue>> {
        let rows = sqlx::query_as::<_, CueRow>(
            r#"
            SELECT id, chat_id, trigger_text, reply_text, expires_at, hit_count
            FROM cues
            WHERE chat_id = ? AND expires_at > datetime('now')
            ORDER BY id ASC
            "#,
        )
        .bind(chat_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Cue::from).collect())
    }

    /// 删除本群的一条约定；不存在或不属于本群返回 false。
    pub async fn remove(&self, chat_id: i64, id: i64) -> Result<bool> {
        let result = sqlx::query("DELETE FROM cues WHERE chat_id = ? AND id = ?")
            .bind(chat_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 清空本群所有约定，返回删除条数。
    pub async fn clear(&self, chat_id: i64) -> Result<u64> {
        let result = sqlx::query("DELETE FROM cues WHERE chat_id = ?")
            .bind(chat_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected())
    }

    /// 命中的约定：`trigger_text` 是 `text` 的子串且未过期。
    ///
    /// 长触发语优先（更具体），最多返回 `limit` 条，避免一次注入过多。
    pub async fn match_cues(&self, chat_id: i64, text: &str) -> Result<Vec<Cue>> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query_as::<_, CueRow>(
            r#"
            SELECT id, chat_id, trigger_text, reply_text, expires_at, hit_count
            FROM cues
            WHERE chat_id = ?
              AND expires_at > datetime('now')
              AND length(trigger_text) >= ?
            ORDER BY length(trigger_text) DESC, id ASC
            "#,
        )
        .bind(chat_id)
        .bind(MIN_TRIGGER_CHARS as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(Cue::from)
            .filter(|cue| text.contains(&cue.trigger_text))
            .collect())
    }

    /// 记录一次命中（命中次数 + 最后命中时间）。
    pub async fn record_hit(&self, id: i64) -> Result<()> {
        let _ = sqlx::query(
            "UPDATE cues SET hit_count = hit_count + 1, last_hit_at = datetime('now') WHERE id = ?",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 清理已过期约定，返回删除条数。
    pub async fn purge_expired(&self) -> Result<u64> {
        let result = sqlx::query("DELETE FROM cues WHERE expires_at <= datetime('now')")
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected())
    }
}

fn normalize(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::{connect_main, in_memory_main_url};

    async fn test_store(name: &str) -> CueStore {
        let url = in_memory_main_url(name);
        let pool = connect_main(&url).await.expect("connect");
        CueStore::new(pool)
    }

    #[tokio::test]
    async fn cue_roundtrip() {
        let st = test_store("cue_roundtrip").await;
        st.add(1, "下雨了", "带伞了吗猪", 999).await.expect("add");
        let hits = st.match_cues(1, "外面下雨了好大").await.expect("match");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].reply_text, "带伞了吗猪");

        st.record_hit(hits[0].id).await.expect("hit");
        let listed = st.list(1).await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].hit_count, 1);

        assert!(st.remove(1, hits[0].id).await.expect("remove"));
        assert!(st.list(1).await.expect("list").is_empty());
        assert!(!st.remove(1, hits[0].id).await.expect("remove twice"));
    }

    #[tokio::test]
    async fn cue_not_cross_chat() {
        let st = test_store("cue_cross_chat").await;
        st.add(1, "下雨了", "带伞了吗猪", 999).await.expect("add");
        let other = st.match_cues(2, "外面下雨了").await.expect("match");
        assert!(other.is_empty(), "cue 不应跨群命中");
        let same = st.match_cues(1, "外面下雨了").await.expect("match");
        assert_eq!(same.len(), 1);
    }

    #[tokio::test]
    async fn expired_cue_ignored() {
        let st = test_store("cue_expired").await;
        let id = st.add(1, "下雨了", "带伞了吗猪", 999).await.expect("add");
        sqlx::query("UPDATE cues SET expires_at = datetime('now', '-1 day') WHERE id = ?")
            .bind(id)
            .execute(&st.pool)
            .await
            .expect("expire");
        assert!(st
            .match_cues(1, "外面下雨了")
            .await
            .expect("match")
            .is_empty());
        assert!(st.list(1).await.expect("list").is_empty());
        assert_eq!(st.purge_expired().await.expect("purge"), 1);
    }

    #[tokio::test]
    async fn short_trigger_rejected_and_not_matched() {
        let st = test_store("cue_short").await;
        assert!(st.add(1, "雨", "带伞了吗猪", 999).await.is_err());
        // 即便历史数据里存在单字触发，也不命中。
        sqlx::query(
            "INSERT INTO cues (chat_id, trigger_text, reply_text, expires_at) \
             VALUES (1, '雨', '带伞了吗猪', datetime('now', '+1 day'))",
        )
        .execute(&st.pool)
        .await
        .expect("insert legacy");
        assert!(st
            .match_cues(1, "外面下雨了")
            .await
            .expect("match")
            .is_empty());
    }

    #[tokio::test]
    async fn clear_only_touches_one_chat() {
        let st = test_store("cue_clear").await;
        st.add(1, "下雨了", "带伞", 1).await.expect("add");
        st.add(2, "下雨了", "带伞", 1).await.expect("add");
        assert_eq!(st.clear(1).await.expect("clear"), 1);
        assert!(st.list(1).await.expect("list").is_empty());
        assert_eq!(st.list(2).await.expect("list").len(), 1);
    }
}
