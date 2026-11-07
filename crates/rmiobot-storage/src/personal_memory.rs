use anyhow::{anyhow, Result};
use sqlx::{Sqlite, SqlitePool, Transaction};
use std::collections::HashSet;

pub const GLOBAL_MEMORY_SCOPE: i64 = 0;

/// 记忆的可见范围。
///
/// - `Global`：以用户为主体、脱离原群仍成立的个人事实，跟随 `user_id` 跨群可见；
/// - `Session`：群内事件、约定、接梗、转述与聊天摘要，只在写入时的 `chat_id` 可见。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryScope {
    Global,
    Session,
}

impl MemoryScope {
    /// 存库字面量。
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryScope::Global => "global",
            MemoryScope::Session => "session",
        }
    }

    /// 由「显式 scope 列 + scope_chat_id」推出有效范围。
    ///
    /// 旧数据没有 scope 列（`None`）时按 `scope_chat_id` 推导：0 是历史全局行，
    /// 其余一律视为 `Session`（绝不自动提升为全局，避免群聊内容串到别的群）。
    pub fn from_parts(raw: Option<&str>, scope_chat_id: i64) -> Self {
        match raw.map(str::trim) {
            Some("global") => MemoryScope::Global,
            Some("session") => MemoryScope::Session,
            _ if scope_chat_id == GLOBAL_MEMORY_SCOPE => MemoryScope::Global,
            _ => MemoryScope::Session,
        }
    }

    /// 写入时使用的 scope_chat_id：全局统一落在哨兵 0，会话落在当前 chat。
    pub fn scope_chat_id(self, chat_id: i64) -> i64 {
        match self {
            MemoryScope::Global => GLOBAL_MEMORY_SCOPE,
            MemoryScope::Session => chat_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PersonalMemoryEntry {
    pub scope_chat_id: i64,
    pub scope: MemoryScope,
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

/// `/记忆` 列表项：带范围与更新时间，便于用户自己核对。
#[derive(Debug, Clone, PartialEq)]
pub struct PersonalMemoryListItem {
    pub scope: MemoryScope,
    pub memory_key: String,
    pub kind: String,
    pub content: String,
    pub confidence: f64,
    pub updated_at: String,
}

/// 用户自己的记忆清单（全局 + 当前会话）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PersonalMemoryListing {
    pub global: Vec<PersonalMemoryListItem>,
    pub session: Vec<PersonalMemoryListItem>,
}

/// `/忘记` 的删除结果，按范围分开计数，便于回执说明。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForgetReport {
    pub global_removed: u64,
    pub session_removed: u64,
}

impl ForgetReport {
    pub fn total(&self) -> u64 {
        self.global_removed + self.session_removed
    }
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
        let rows = sqlx::query_as::<_, (i64, Option<String>, String, String, String, f64, Option<String>, Option<String>)>(
            r#"
            SELECT scope_chat_id, scope, memory_key, kind, content, confidence, tags, valid_from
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
                |(
                    scope_chat_id,
                    scope,
                    memory_key,
                    kind,
                    content,
                    confidence,
                    tags,
                    valid_from,
                )| {
                    PersonalMemoryEntry {
                        scope_chat_id,
                        scope: MemoryScope::from_parts(scope.as_deref(), scope_chat_id),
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

    /// 用户自己的记忆清单：全局条目（跨群）+ 当前会话条目，带更新时间。
    ///
    /// 与 `snapshot` 不同，这里不做置信度过滤、也不做字符预算裁剪 —— 用户要看到自己的全部条目
    /// 才能判断哪条该 `/忘记`。
    pub async fn list_for_user(
        &self,
        user_id: i64,
        chat_id: i64,
        limit: u32,
    ) -> Result<PersonalMemoryListing> {
        if user_id <= 0 {
            return Ok(PersonalMemoryListing::default());
        }
        let global = self
            .list_scope(user_id, GLOBAL_MEMORY_SCOPE, limit)
            .await?;
        let session = self.list_scope(user_id, chat_id, limit).await?;
        Ok(PersonalMemoryListing { global, session })
    }

    async fn list_scope(
        &self,
        user_id: i64,
        scope_chat_id: i64,
        limit: u32,
    ) -> Result<Vec<PersonalMemoryListItem>> {
        let rows = sqlx::query_as::<_, (Option<String>, String, String, String, f64, String)>(
            r#"
            SELECT scope, memory_key, kind, content, confidence, updated_at
            FROM personal_memories
            WHERE user_id = ? AND scope_chat_id = ?
            ORDER BY updated_at DESC, id DESC
            LIMIT ?
            "#,
        )
        .bind(user_id)
        .bind(scope_chat_id)
        .bind(limit.max(1) as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(scope, memory_key, kind, content, confidence, updated_at)| {
                    PersonalMemoryListItem {
                        scope: MemoryScope::from_parts(scope.as_deref(), scope_chat_id),
                        memory_key,
                        kind,
                        content,
                        confidence,
                        updated_at,
                    }
                },
            )
            .collect())
    }

    /// `/忘记 <关键词>`：删除该用户自己的、内容命中关键词的全局条目 + 当前会话条目。
    ///
    /// 只碰 `scope_chat_id IN (0, chat_id)`，永远不会删除别的群或别的用户的记忆。
    /// 返回按范围分开的删除条数。
    pub async fn forget_matching(
        &self,
        user_id: i64,
        chat_id: i64,
        keyword: &str,
    ) -> Result<ForgetReport> {
        let keyword = keyword.trim();
        if user_id <= 0 || keyword.is_empty() {
            return Ok(ForgetReport::default());
        }
        if keyword.chars().count() > 32 {
            return Err(anyhow!("关键词过长"));
        }
        let mut tx = self.pool.begin().await?;
        // instr() 而非 LIKE：关键词里的 % / _ 不必转义，中文也不需要分词。
        let global = sqlx::query(
            "DELETE FROM personal_memories \
             WHERE user_id = ? AND scope_chat_id = ? AND instr(content, ?) > 0",
        )
        .bind(user_id)
        .bind(GLOBAL_MEMORY_SCOPE)
        .bind(keyword)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let session = if chat_id == GLOBAL_MEMORY_SCOPE {
            0
        } else {
            sqlx::query(
                "DELETE FROM personal_memories \
                 WHERE user_id = ? AND scope_chat_id = ? AND instr(content, ?) > 0",
            )
            .bind(user_id)
            .bind(chat_id)
            .bind(keyword)
            .execute(&mut *tx)
            .await?
            .rows_affected()
        };
        tx.commit().await?;
        Ok(ForgetReport {
            global_removed: global,
            session_removed: session,
        })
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
                    // scope 列由 scope_chat_id 推导，写入时与检索口径保持一致（0 = 全局）。
                    let scope = MemoryScope::from_parts(None, *scope_chat_id).as_str();
                    let result = sqlx::query(
                        r#"
                        INSERT INTO personal_memories (
                            user_id, scope_chat_id, scope, memory_key, kind, content, confidence,
                            source_chat_id, source_message_id, tags, valid_from
                        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                        ON CONFLICT(user_id, scope_chat_id, memory_key) DO UPDATE SET
                            scope = excluded.scope,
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
                    .bind(scope)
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
        "identity"
            | "preference"
            | "interest"
            | "communication"
            | "project"
            | "relationship"
            | "location"
            | "habit"
            | "goal"
            | "skill"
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

    fn upsert(scope_chat_id: i64, key: &str, kind: &str, content: &str) -> PersonalMemoryMutation {
        PersonalMemoryMutation::Upsert {
            scope_chat_id,
            memory_key: key.into(),
            kind: kind.into(),
            content: content.into(),
            confidence: 0.9,
            tags: Vec::new(),
            valid_from: None,
        }
    }

    /// 全局条目（个人事实）在另一个群里依然可见，并带上 global 范围。
    #[tokio::test]
    async fn global_fact_is_visible_from_another_chat() {
        let store = store("personal_memory_global_cross_chat").await;
        store
            .apply_mutations(
                42,
                -100,
                1,
                &[upsert(0, "preference.allergy", "preference", "对花生过敏")],
                0.8,
                12,
            )
            .await
            .expect("apply");

        let other = store.snapshot(42, -200, 0.8, 12).await.expect("snapshot");
        assert_eq!(other.global.len(), 1, "全局条目必须跨群可见");
        assert_eq!(other.global[0].content, "对花生过敏");
        assert_eq!(other.global[0].scope, MemoryScope::Global);
        assert!(other.chat.is_empty());

        // 别的用户看不到这条。
        assert!(store
            .snapshot(43, -200, 0.8, 12)
            .await
            .expect("other user")
            .global
            .is_empty());
    }

    /// 本群事件（session 条目）在别的群里不可见。
    #[tokio::test]
    async fn session_fact_does_not_leak_to_another_chat() {
        let store = store("personal_memory_session_isolation").await;
        store
            .apply_mutations(
                42,
                -100,
                1,
                &[upsert(
                    -100,
                    "relationship.group_event",
                    "relationship",
                    "昨天本群有人退群",
                )],
                0.8,
                12,
            )
            .await
            .expect("apply");

        let same = store.snapshot(42, -100, 0.8, 12).await.expect("same chat");
        assert_eq!(same.chat.len(), 1);
        assert_eq!(same.chat[0].scope, MemoryScope::Session);
        assert!(same.global.is_empty());

        let other = store.snapshot(42, -200, 0.8, 12).await.expect("other chat");
        assert!(other.chat.is_empty(), "session 条目不得跨群串");
        assert!(other.global.is_empty());
        assert!(store
            .list_for_user(42, -200, 20)
            .await
            .expect("listing")
            .session
            .is_empty());
    }

    /// 旧数据没有 scope 列：非 0 的 scope_chat_id 一律按 session 处理，不自动提升为全局。
    #[tokio::test]
    async fn legacy_rows_without_scope_default_to_session() {
        let store = store("personal_memory_legacy_scope").await;
        sqlx::query(
            r#"
            INSERT INTO personal_memories (
                user_id, scope_chat_id, memory_key, kind, content, confidence,
                source_chat_id, source_message_id, scope
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL)
            "#,
        )
        .bind(42_i64)
        .bind(-100_i64)
        .bind("habit.legacy")
        .bind("habit")
        .bind("习惯在群里半夜冒泡")
        .bind(0.9_f64)
        .bind(-100_i64)
        .bind(1_i32)
        .execute(&store.pool)
        .await
        .expect("insert legacy row");

        let same = store.snapshot(42, -100, 0.8, 12).await.expect("same chat");
        assert_eq!(same.chat.len(), 1);
        assert_eq!(
            same.chat[0].scope,
            MemoryScope::Session,
            "缺省 scope 必须视为 session"
        );
        let other = store.snapshot(42, -200, 0.8, 12).await.expect("other chat");
        assert!(other.chat.is_empty());
        assert!(other.global.is_empty(), "旧数据不得被自动提升为全局");
    }

    /// `/记忆` 清单按范围分开，并带更新时间。
    #[tokio::test]
    async fn listing_separates_global_and_session_with_dates() {
        let store = store("personal_memory_listing").await;
        store
            .apply_mutations(
                42,
                -100,
                1,
                &[
                    upsert(0, "identity.nickname", "identity", "称呼他阿七"),
                    upsert(-100, "relationship.joke", "relationship", "本群把周一叫重置日"),
                ],
                0.8,
                12,
            )
            .await
            .expect("apply");

        let listing = store.list_for_user(42, -100, 20).await.expect("listing");
        assert_eq!(listing.global.len(), 1);
        assert_eq!(listing.global[0].scope, MemoryScope::Global);
        assert_eq!(listing.global[0].kind, "identity");
        assert!(!listing.global[0].updated_at.is_empty());
        assert_eq!(listing.session.len(), 1);
        assert_eq!(listing.session[0].scope, MemoryScope::Session);

        // 换一个群：只剩全局条目。
        let other = store.list_for_user(42, -200, 20).await.expect("listing");
        assert_eq!(other.global.len(), 1);
        assert!(other.session.is_empty());
    }

    /// `/忘记` 只删自己的、命中关键词的全局 + 本群条目；别的群和别的用户不受影响。
    #[tokio::test]
    async fn forget_matching_removes_only_own_global_and_current_session() {
        let store = store("personal_memory_forget").await;
        store
            .apply_mutations(
                42,
                -100,
                1,
                &[
                    upsert(0, "preference.allergy", "preference", "对花生过敏"),
                    upsert(-100, "relationship.allergy_joke", "relationship", "本群笑他过敏"),
                    upsert(0, "identity.nickname", "identity", "称呼他阿七"),
                ],
                0.8,
                12,
            )
            .await
            .expect("apply");
        store
            .apply_mutations(
                42,
                -200,
                1,
                &[upsert(-200, "habit.other_group", "habit", "别的群说他过敏")],
                0.8,
                12,
            )
            .await
            .expect("other chat");
        store
            .apply_mutations(
                43,
                -100,
                1,
                &[upsert(0, "preference.allergy", "preference", "对花生过敏")],
                0.8,
                12,
            )
            .await
            .expect("other user");

        let report = store
            .forget_matching(42, -100, "过敏")
            .await
            .expect("forget");
        assert_eq!(report.global_removed, 1);
        assert_eq!(report.session_removed, 1);
        assert_eq!(report.total(), 2);

        // 本群与全局里只留下昵称那条。
        let listing = store.list_for_user(42, -100, 20).await.expect("listing");
        assert_eq!(listing.global.len(), 1);
        assert!(listing.global[0].content.contains("阿七"));
        assert!(listing.session.is_empty());
        // 别的群的条目没有被删。
        assert_eq!(
            store
                .list_for_user(42, -200, 20)
                .await
                .expect("other chat")
                .session
                .len(),
            1
        );
        // 别的用户的同名条目没有被删。
        assert_eq!(
            store
                .list_for_user(43, -100, 20)
                .await
                .expect("other user")
                .global
                .len(),
            1
        );
    }

    /// 提炼 prompt 允许的 10 种 kind 都必须能落库（此前 location/habit/goal/skill 会被拒）。
    #[tokio::test]
    async fn every_extraction_kind_is_accepted() {
        let store = store("personal_memory_kinds").await;
        for (index, kind) in [
            "identity",
            "preference",
            "interest",
            "communication",
            "project",
            "relationship",
            "location",
            "habit",
            "goal",
            "skill",
        ]
        .iter()
        .enumerate()
        {
            store
                .apply_mutations(
                    42,
                    -100,
                    1,
                    &[upsert(0, &format!("kind.test{index}"), kind, "一条测试事实")],
                    0.8,
                    12,
                )
                .await
                .unwrap_or_else(|error| panic!("kind {kind} 应被接受: {error}"));
        }
        assert_eq!(
            store
                .snapshot(42, -100, 0.8, 20)
                .await
                .expect("snapshot")
                .global
                .len(),
            10
        );
    }
}
