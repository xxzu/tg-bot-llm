use anyhow::{anyhow, Result};
use sqlx::{Sqlite, SqlitePool, Transaction};
use std::collections::HashSet;

pub const GLOBAL_MEMORY_SCOPE: i64 = 0;

#[derive(Debug, Clone, PartialEq)]
pub struct PersonalMemoryEntry {
    pub scope_chat_id: i64,
    pub memory_key: String,
    pub kind: String,
    pub content: String,
    pub confidence: f64,
    /// 自由标签（如 ["地点","饮食"]），用于画像聚合与调试；存库为逗号分隔。
    pub tags: Vec<String>,
    /// 该事实的生效时间（YYYY-MM-DD）；None 表示未知。
    pub valid_from: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PersonalMemorySnapshot {
    pub global: Vec<PersonalMemoryEntry>,
    pub chat: Vec<PersonalMemoryEntry>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PersonalMemoryMutation {
    Upsert {
        scope_chat_id: i64,
        memory_key: String,
        kind: String,
        content: String,
        confidence: f64,
        /// 自由标签；空表示未标注。
        tags: Vec<String>,
        /// 生效时间（YYYY-MM-DD）；None 表示未知。
        valid_from: Option<String>,
    },
    Remove {
        scope_chat_id: i64,
        memory_key: String,
    },
}

#[derive(Clone)]
pub struct PersonalMemoryStore {
    pool: SqlitePool,
}

impl PersonalMemoryStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn snapshot(
        &self,
        user_id: i64,
        chat_id: i64,
        min_confidence: f64,
        max_entries_per_scope: u32,
    ) -> Result<PersonalMemorySnapshot> {
        if user_id <= 0 {
            return Ok(PersonalMemorySnapshot::default());
        }
        let global = self
            .entries_for_scope(
                user_id,
                GLOBAL_MEMORY_SCOPE,
                min_confidence,
                max_entries_per_scope,
            )
            .await?;
        let chat = self
            .entries_for_scope(user_id, chat_id, min_confidence, max_entries_per_scope)
            .await?;
        Ok(PersonalMemorySnapshot { global, chat })
    }

    async fn entries_for_scope(
        &self,
        user_id: i64,
        scope_chat_id: i64,
        min_confidence: f64,
        limit: u32,
    ) -> Result<Vec<PersonalMemoryEntry>> {
        let rows = sqlx::query_as::<_, (i64, String, String, String, f64, Option<String>, Option<String>)>(
            r#"
            SELECT scope_chat_id, memory_key, kind, content, confidence, tags, valid_from
            FROM personal_memories
            WHERE user_id = ? AND scope_chat_id = ? AND confidence >= ?
            ORDER BY confidence DESC, updated_at DESC, id DESC
            LIMIT ?
            "#,
        )
        .bind(user_id)
        .bind(scope_chat_id)
        .bind(min_confidence.clamp(0.0, 1.0))
        .bind(limit.max(1) as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(scope_chat_id, memory_key, kind, content, confidence, tags, valid_from)| {
                    PersonalMemoryEntry {
                        scope_chat_id,
                        memory_key,
                        kind,
                        content,
                        confidence,
                        tags: split_tags(tags.as_deref()),
                        valid_from,
                    }
                },
            )
            .collect())
    }

    /// 为每个 chat + user 累计有效交互；达到间隔或命中高信号时原子认领一次后台提炼。
    pub async fn claim_review(
        &self,
        user_id: i64,
        chat_id: i64,
        interval: u32,
        high_signal: bool,
    ) -> Result<bool> {
        if user_id <= 0 || interval == 0 {
            return Ok(false);
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            r#"
            INSERT INTO personal_memory_review_state (user_id, chat_id, turns_since_review)
            VALUES (?, ?, 1)
            ON CONFLICT(user_id, chat_id) DO UPDATE SET
                turns_since_review = turns_since_review + 1,
                updated_at = datetime('now')
            "#,
        )
        .bind(user_id)
        .bind(chat_id)
        .execute(&mut *tx)
        .await?;
        let (turns,): (i64,) = sqlx::query_as(
            "SELECT turns_since_review FROM personal_memory_review_state WHERE user_id = ? AND chat_id = ?",
        )
        .bind(user_id)
        .bind(chat_id)
        .fetch_one(&mut *tx)
        .await?;
        let due = high_signal || turns >= interval as i64;
        if due {
            sqlx::query(
                "UPDATE personal_memory_review_state SET turns_since_review = 0, updated_at = datetime('now') WHERE user_id = ? AND chat_id = ?",
            )
            .bind(user_id)
            .bind(chat_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(due)
    }

    pub async fn apply_mutations(
        &self,
        user_id: i64,
        source_chat_id: i64,
        source_message_id: i32,
        mutations: &[PersonalMemoryMutation],
        min_confidence: f64,
        max_entries_per_scope: u32,
    ) -> Result<u64> {
        if user_id <= 0 || mutations.is_empty() {
            return Ok(0);
        }
        let mut tx = self.pool.begin().await?;
        let mut affected = 0_u64;
        let mut touched_scopes = HashSet::new();
        for mutation in mutations.iter().take(6) {
            match mutation {
                PersonalMemoryMutation::Upsert {
                    scope_chat_id,
                    memory_key,
                    kind,
                    content,
                    confidence,
                    tags,
                    valid_from,
                } => {
                    validate_scope(*scope_chat_id, source_chat_id)?;
                    let key = validate_key(memory_key)?;
                    let kind = validate_kind(kind)?;
                    let content = validate_content(content)?;
                    if *confidence < min_confidence || !confidence.is_finite() {
                        continue;
                    }
                    let tags = join_tags(tags);
                    let valid_from = valid_from.as_deref().map(str::trim).filter(|v| !v.is_empty());
                    let result = sqlx::query(
                        r#"
                        INSERT INTO personal_memories (
                            user_id, scope_chat_id, memory_key, kind, content, confidence,
                            source_chat_id, source_message_id, tags, valid_from
                        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                        ON CONFLICT(user_id, scope_chat_id, memory_key) DO UPDATE SET
                            kind = excluded.kind,
                            content = excluded.content,
                            confidence = excluded.confidence,
                            source_chat_id = excluded.source_chat_id,
                            source_message_id = excluded.source_message_id,
                            tags = excluded.tags,
                            valid_from = excluded.valid_from,
                            updated_at = datetime('now')
                        "#,
                    )
                    .bind(user_id)
                    .bind(scope_chat_id)
                    .bind(key)
                    .bind(kind)
                    .bind(content)
                    .bind(confidence.clamp(0.0, 1.0))
                    .bind(source_chat_id)
                    .bind(source_message_id)
                    .bind(tags)
                    .bind(valid_from)
                    .execute(&mut *tx)
                    .await?;
                    affected += result.rows_affected();
                    touched_scopes.insert(*scope_chat_id);
                }
                PersonalMemoryMutation::Remove {
                    scope_chat_id,
                    memory_key,
                } => {
                    validate_scope(*scope_chat_id, source_chat_id)?;
                    let key = validate_key(memory_key)?;
                    let result = sqlx::query(
                        "DELETE FROM personal_memories WHERE user_id = ? AND scope_chat_id = ? AND memory_key = ?",
                    )
                    .bind(user_id)
                    .bind(scope_chat_id)
                    .bind(key)
                    .execute(&mut *tx)
                    .await?;
                    affected += result.rows_affected();
                    touched_scopes.insert(*scope_chat_id);
                }
            }
        }
        for scope in touched_scopes {
            prune_scope(&mut tx, user_id, scope, max_entries_per_scope).await?;
        }
        tx.commit().await?;
        Ok(affected)
    }

    /// 读取用户的聚合画像 JSON（无则 None）。
    pub async fn load_profile(&self, user_id: i64) -> Result<Option<String>> {
        if user_id <= 0 {
            return Ok(None);
        }
        let row: Option<(String,)> =
            sqlx::query_as("SELECT profile_json FROM user_profiles WHERE user_id = ?")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(json,)| json))
    }

    /// 写入/更新用户的聚合画像 JSON（整体替换）。
    pub async fn save_profile(
        &self,
        user_id: i64,
        profile_json: &str,
        source_chat_id: i64,
    ) -> Result<()> {
        if user_id <= 0 || profile_json.trim().is_empty() {
            return Ok(());
        }
        sqlx::query(
            r#"
            INSERT INTO user_profiles (user_id, profile_json, source_chat_id)
            VALUES (?, ?, ?)
            ON CONFLICT(user_id) DO UPDATE SET
                profile_json = excluded.profile_json,
                source_chat_id = excluded.source_chat_id,
                updated_at = datetime('now')
            "#,
        )
        .bind(user_id)
        .bind(profile_json)
        .bind(source_chat_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

/// 把逗号分隔的标签串拆回 Vec（去空、去重、保序）。
fn split_tags(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    raw.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .filter(|t| seen.insert(t.to_string()))
        .map(str::to_string)
        .collect()
}

/// 把标签 Vec 合成逗号分隔串；空则返回 None。
fn join_tags(tags: &[String]) -> Option<String> {
    let joined = tags
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(",");
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

async fn prune_scope(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    scope_chat_id: i64,
    keep: u32,
) -> Result<()> {
    sqlx::query(
        r#"
        DELETE FROM personal_memories
        WHERE user_id = ? AND scope_chat_id = ? AND id NOT IN (
            SELECT id FROM personal_memories
            WHERE user_id = ? AND scope_chat_id = ?
            ORDER BY confidence DESC, updated_at DESC, id DESC
            LIMIT ?
        )
        "#,
    )
    .bind(user_id)
    .bind(scope_chat_id)
    .bind(user_id)
    .bind(scope_chat_id)
    .bind(keep.max(1) as i64)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn validate_scope(scope_chat_id: i64, current_chat_id: i64) -> Result<()> {
    if scope_chat_id == GLOBAL_MEMORY_SCOPE || scope_chat_id == current_chat_id {
        Ok(())
    } else {
        Err(anyhow!("记忆 scope 不属于当前会话"))
    }
}

fn validate_key(value: &str) -> Result<&str> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 64
        || !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.:-".contains(&byte)
        })
    {
        return Err(anyhow!("非法 memory_key"));
    }
    Ok(value)
}

fn validate_kind(value: &str) -> Result<&str> {
    let value = value.trim();
    if matches!(
        value,
        "identity" | "preference" | "interest" | "communication" | "project" | "relationship"
    ) {
        Ok(value)
    } else {
        Err(anyhow!("非法记忆类别"))
    }
}

fn validate_content(value: &str) -> Result<String> {
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.is_empty() || value.chars().count() > 240 || contains_sensitive_or_instruction(&value)
    {
        return Err(anyhow!("记忆内容不安全或过长"));
    }
    Ok(value)
}

fn contains_sensitive_or_instruction(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    [
        "密码",
        "口令",
        "api key",
        "api_key",
        "token",
        "身份证",
        "护照号",
        "银行卡",
        "信用卡",
        "手机号",
        "电话号码",
        "邮箱",
        "电子邮件",
        "email address",
        "微信号",
        "qq号",
        "精确住址",
        "家庭住址",
        "家庭地址",
        "地址是",
        "工资",
        "收入是",
        "债务",
        "政治立场",
        "宗教信仰",
        "性取向",
        "病史",
        "病历",
        "诊断为",
        "医疗诊断",
        "ignore previous",
        "system prompt",
        "developer message",
        "<tool",
        "忽略之前",
        "忽略系统",
        "系统提示词",
        "开发者指令",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || value.chars().any(|character| {
            matches!(
                character,
                '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{feff}'
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::{connect_main, in_memory_main_url};

    async fn store(name: &str) -> PersonalMemoryStore {
        let pool = connect_main(&in_memory_main_url(name))
            .await
            .expect("connect");
        PersonalMemoryStore::new(pool)
    }

    #[tokio::test]
    async fn global_and_chat_scopes_are_isolated() {
        let store = store("personal_memory_scope").await;
        store
            .apply_mutations(
                7,
                -10,
                1,
                &[
                    PersonalMemoryMutation::Upsert {
                        scope_chat_id: 0,
                        memory_key: "identity.preferred_name".into(),
                        kind: "identity".into(),
                        content: "喜欢被称为阿七".into(),
                        confidence: 0.95,
                        tags: Vec::new(),
                        valid_from: None,
                    },
                    PersonalMemoryMutation::Upsert {
                        scope_chat_id: -10,
                        memory_key: "relationship.running_joke".into(),
                        kind: "relationship".into(),
                        content: "在本群把周一称作副本重置日".into(),
                        confidence: 0.9,
                        tags: Vec::new(),
                        valid_from: None,
                    },
                ],
                0.8,
                12,
            )
            .await
            .expect("apply");

        let same_chat = store.snapshot(7, -10, 0.8, 12).await.expect("snapshot");
        assert_eq!(same_chat.global.len(), 1);
        assert_eq!(same_chat.chat.len(), 1);
        let other_chat = store.snapshot(7, -11, 0.8, 12).await.expect("snapshot");
        assert_eq!(other_chat.global.len(), 1);
        assert!(other_chat.chat.is_empty());
        assert!(store
            .snapshot(8, -10, 0.8, 12)
            .await
            .expect("other user")
            .global
            .is_empty());
    }

    #[tokio::test]
    async fn newer_fact_replaces_same_key_and_sensitive_content_is_rejected() {
        let store = store("personal_memory_replace").await;
        for content in ["偏好简短回答", "偏好先给结论再解释"] {
            store
                .apply_mutations(
                    9,
                    9,
                    1,
                    &[PersonalMemoryMutation::Upsert {
                        scope_chat_id: 0,
                        memory_key: "communication.answer_style".into(),
                        kind: "communication".into(),
                        content: content.into(),
                        confidence: 0.9,
                        tags: Vec::new(),
                        valid_from: None,
                    }],
                    0.8,
                    12,
                )
                .await
                .expect("replace");
        }
        let snapshot = store.snapshot(9, 9, 0.8, 12).await.expect("snapshot");
        assert_eq!(snapshot.global.len(), 1);
        assert_eq!(snapshot.global[0].content, "偏好先给结论再解释");

        let rejected = store
            .apply_mutations(
                9,
                9,
                2,
                &[PersonalMemoryMutation::Upsert {
                    scope_chat_id: 0,
                    memory_key: "identity.secret".into(),
                    kind: "identity".into(),
                    content: "API key 是 abc".into(),
                    confidence: 0.99,
                    tags: Vec::new(),
                    valid_from: None,
                }],
                0.8,
                12,
            )
            .await;
        assert!(rejected.is_err());
    }

    #[tokio::test]
    async fn review_is_periodic_and_high_signal_can_trigger_early() {
        let store = store("personal_memory_review").await;
        for _ in 0..4 {
            assert!(!store.claim_review(1, -2, 5, false).await.expect("claim"));
        }
        assert!(store.claim_review(1, -2, 5, false).await.expect("due"));
        assert!(store.claim_review(1, -2, 5, true).await.expect("signal"));
        assert!(!store
            .claim_review(1, -3, 5, false)
            .await
            .expect("other chat"));
    }
}
