//! GeminiBot SQLite → RmioBot 的幂等迁移。
//!
//! 旧库始终只读；默认 dry-run，只有显式 `apply=true` 才提交。

use anyhow::{Context, Result};
use sqlx::{Acquire, Row, Sqlite, SqlitePool, Transaction};
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyMigrationReport {
    pub group_settings: u64,
    pub warnings: u64,
    pub bot_whitelist: u64,
    pub bot_pending: u64,
    pub ignored_users: u64,
    pub banned_users: u64,
    pub violations: u64,
    pub bayes_states: u64,
    pub bayes_samples: u64,
    pub spam_records: u64,
    pub applied: bool,
}

pub async fn backup_sqlite(pool: &SqlitePool, destination: &Path) -> Result<()> {
    if destination.exists() {
        anyhow::bail!("备份目标已存在: {}", destination.display());
    }
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建备份目录失败: {}", parent.display()))?;
    }
    let destination = destination.to_str().context("备份路径不是有效 UTF-8")?;
    sqlx::query("VACUUM INTO ?")
        .bind(destination)
        .execute(pool)
        .await
        .context("SQLite 在线备份失败")?;
    Ok(())
}

async fn attach_legacy(tx: &mut Transaction<'_, Sqlite>, legacy_path: &Path) -> Result<()> {
    let path = legacy_path
        .canonicalize()
        .with_context(|| format!("旧数据库不存在: {}", legacy_path.display()))?;
    let path = path.to_str().context("旧数据库路径不是有效 UTF-8")?;
    let read_only_uri = format!("file:{path}?mode=ro");
    sqlx::query("ATTACH DATABASE ? AS legacy")
        .bind(read_only_uri)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("附加旧数据库失败: {}", legacy_path.display()))?;
    Ok(())
}

async fn legacy_table_exists(tx: &mut Transaction<'_, Sqlite>, table: &str) -> Result<bool> {
    let row = sqlx::query(
        "SELECT EXISTS(SELECT 1 FROM legacy.sqlite_master WHERE type='table' AND name = ?)",
    )
    .bind(table)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get::<i64, _>(0) != 0)
}

async fn legacy_column_exists(
    tx: &mut Transaction<'_, Sqlite>,
    table: &str,
    column: &str,
) -> Result<bool> {
    if !legacy_table_exists(tx, table).await? {
        return Ok(false);
    }
    let found: Option<(i64,)> =
        sqlx::query_as("SELECT 1 FROM pragma_table_info(?, 'legacy') WHERE name = ? LIMIT 1")
            .bind(table)
            .bind(column)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(found.is_some())
}

async fn run_copy(tx: &mut Transaction<'_, Sqlite>, table: &str, sql: &str) -> Result<u64> {
    if !legacy_table_exists(tx, table).await? {
        return Ok(0);
    }
    Ok(sqlx::query(sql).execute(&mut **tx).await?.rows_affected())
}

async fn finish(tx: Transaction<'_, Sqlite>, apply: bool) -> Result<()> {
    if apply {
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    Ok(())
}

pub async fn migrate_group_admin(
    target: &SqlitePool,
    legacy_path: &Path,
    apply: bool,
) -> Result<LegacyMigrationReport> {
    let mut conn = target.acquire().await?;
    let mut tx = conn.begin().await?;
    attach_legacy(&mut tx, legacy_path).await?;

    let has_extended_group_config = legacy_column_exists(&mut tx, "group_config", "vl_image_mod")
        .await?
        && legacy_column_exists(&mut tx, "group_config", "delete_service_messages").await?
        && legacy_column_exists(&mut tx, "group_config", "agent_web_tools").await?;
    let group_sql = if has_extended_group_config {
        r#"
        INSERT INTO group_settings (
            chat_id, ai_reply, bayes_enabled, bot_guard_enabled,
            vl_image_mod_enabled, delete_service_messages_enabled,
            agent_web_tools_enabled, updated_at
        )
        SELECT chat_id, ai_reply, bayes_spam, bot_guard, vl_image_mod,
               delete_service_messages, agent_web_tools, datetime('now')
        FROM legacy.group_config
        WHERE true
        ON CONFLICT(chat_id) DO UPDATE SET
            ai_reply=excluded.ai_reply,
            bayes_enabled=excluded.bayes_enabled,
            bot_guard_enabled=excluded.bot_guard_enabled,
            vl_image_mod_enabled=excluded.vl_image_mod_enabled,
            delete_service_messages_enabled=excluded.delete_service_messages_enabled,
            agent_web_tools_enabled=excluded.agent_web_tools_enabled,
            updated_at=excluded.updated_at
        "#
    } else {
        r#"
        INSERT INTO group_settings (
            chat_id, ai_reply, bayes_enabled, bot_guard_enabled, updated_at
        )
        SELECT chat_id, ai_reply, bayes_spam, bot_guard, datetime('now')
        FROM legacy.group_config
        WHERE true
        ON CONFLICT(chat_id) DO UPDATE SET
            ai_reply=excluded.ai_reply,
            bayes_enabled=excluded.bayes_enabled,
            bot_guard_enabled=excluded.bot_guard_enabled,
            updated_at=excluded.updated_at
        "#
    };
    let group_settings = run_copy(&mut tx, "group_config", group_sql)
        .await
        .context("迁移群配置失败")?;

    let warnings = run_copy(
        &mut tx,
        "warnings",
        r#"
        INSERT INTO user_warnings (chat_id, user_id, warning_count, updated_at)
        SELECT chat_id, user_id, MAX(warning_count), datetime('now')
        FROM legacy.warnings GROUP BY chat_id, user_id
        ON CONFLICT(chat_id, user_id) DO UPDATE SET
            warning_count=excluded.warning_count,
            updated_at=excluded.updated_at
        "#,
    )
    .await
    .context("迁移警告计数失败")?;

    let bot_whitelist = run_copy(
        &mut tx,
        "bot_guard_whitelist",
        r#"
        INSERT INTO bot_guard_whitelist (chat_id, bot_id, username, added_by, added_at)
        SELECT chat_id, bot_id, username, added_by, COALESCE(added_at, datetime('now'))
        FROM legacy.bot_guard_whitelist
        WHERE true
        ON CONFLICT(chat_id, bot_id) DO UPDATE SET
            username=excluded.username,
            added_by=excluded.added_by,
            added_at=excluded.added_at
        "#,
    )
    .await
    .context("迁移机器人白名单失败")?;

    let bot_pending = run_copy(
        &mut tx,
        "bot_guard_pending",
        r#"
        INSERT INTO bot_guard_pending (
            chat_id, bot_id, username, join_time, due_time, status, updated_at
        )
        SELECT chat_id, bot_id, username,
               COALESCE(join_time, datetime('now')), due_time, status,
               COALESCE(updated_at, datetime('now'))
        FROM legacy.bot_guard_pending
        WHERE true
        ON CONFLICT(chat_id, bot_id) DO UPDATE SET
            username=excluded.username,
            join_time=excluded.join_time,
            due_time=excluded.due_time,
            status=excluded.status,
            updated_at=excluded.updated_at
        "#,
    )
    .await
    .context("迁移机器人待处理记录失败")?;

    let ignored_users = run_copy(
        &mut tx,
        "ignored_users",
        r#"
        INSERT INTO ignored_users (chat_id, user_id, username, ignored_by, ignored_at)
        SELECT chat_id, user_id, '', COALESCE(ignored_by, 0),
               COALESCE(ignored_at, datetime('now'))
        FROM legacy.ignored_users
        WHERE true
        ON CONFLICT(chat_id, user_id) DO UPDATE SET
            ignored_by=excluded.ignored_by,
            ignored_at=excluded.ignored_at
        "#,
    )
    .await
    .context("迁移忽略用户失败")?;

    let banned_users = run_copy(
        &mut tx,
        "banned_users",
        r#"
        INSERT INTO moderation_bans (
            chat_id, user_id, username, reason, banned_by, source, banned_at, unbanned_at
        )
        SELECT chat_id, user_id, '', COALESCE(reason, ''), COALESCE(banned_by, 0),
               'legacy_python', COALESCE(banned_at, datetime('now')), unbanned_at
        FROM legacy.banned_users
        WHERE chat_id IS NOT NULL
        ON CONFLICT(chat_id, user_id) DO UPDATE SET
            reason=excluded.reason,
            banned_by=excluded.banned_by,
            source=excluded.source,
            banned_at=excluded.banned_at,
            unbanned_at=excluded.unbanned_at
        "#,
    )
    .await
    .context("迁移封禁记录失败")?;

    let violations = run_copy(
        &mut tx,
        "violations",
        r#"
        INSERT OR IGNORE INTO violations (
            chat_id, user_id, username, message_text, violation_type,
            action_taken, created_at, legacy_id
        )
        SELECT chat_id, user_id, COALESCE(username, ''), COALESCE(message_text, ''),
               COALESCE(violation_type, 'other'), COALESCE(action_taken, ''),
               COALESCE(created_at, datetime('now')), id
        FROM legacy.violations
        "#,
    )
    .await
    .context("迁移违规记录失败")?;

    finish(tx, apply).await?;
    sqlx::query("DETACH DATABASE legacy")
        .execute(&mut *conn)
        .await
        .context("卸载旧数据库失败")?;
    Ok(LegacyMigrationReport {
        group_settings,
        warnings,
        bot_whitelist,
        bot_pending,
        ignored_users,
        banned_users,
        violations,
        applied: apply,
        ..LegacyMigrationReport::default()
    })
}

pub async fn migrate_bayes(
    target: &SqlitePool,
    legacy_path: &Path,
    apply: bool,
) -> Result<LegacyMigrationReport> {
    let mut conn = target.acquire().await?;
    let mut tx = conn.begin().await?;
    attach_legacy(&mut tx, legacy_path).await?;

    let bayes_states = run_copy(
        &mut tx,
        "bayes_classifier_state",
        r#"
        INSERT INTO bayes_classifier_state (
            scope, spam_counts, ham_counts, total_spam_words, total_ham_words,
            total_spam_messages, total_ham_messages, vocabulary_size, updated_at
        )
        SELECT scope, spam_counts, ham_counts, total_spam_words, total_ham_words,
               total_spam_messages, total_ham_messages, vocabulary_size,
               COALESCE(updated_at, datetime('now'))
        FROM legacy.bayes_classifier_state
        WHERE true
        ON CONFLICT(scope) DO UPDATE SET
            spam_counts=excluded.spam_counts,
            ham_counts=excluded.ham_counts,
            total_spam_words=excluded.total_spam_words,
            total_ham_words=excluded.total_ham_words,
            total_spam_messages=excluded.total_spam_messages,
            total_ham_messages=excluded.total_ham_messages,
            vocabulary_size=excluded.vocabulary_size,
            updated_at=excluded.updated_at
        "#,
    )
    .await
    .context("迁移贝叶斯状态失败")?;

    let bayes_samples = run_copy(
        &mut tx,
        "bayes_trained_samples",
        r#"
        INSERT INTO bayes_trained_samples (
            content_hash, scope, training_target, message_text, label,
            chat_id, user_id, created_at
        )
        SELECT content_hash, scope, training_target, message_text, label,
               chat_id, user_id, COALESCE(created_at, datetime('now'))
        FROM legacy.bayes_trained_samples
        WHERE true
        ON CONFLICT(content_hash, scope, training_target) DO UPDATE SET
            message_text=excluded.message_text,
            label=excluded.label,
            chat_id=excluded.chat_id,
            user_id=excluded.user_id,
            created_at=excluded.created_at
        "#,
    )
    .await
    .context("迁移贝叶斯训练样本失败")?;

    let spam_records = run_copy(
        &mut tx,
        "bayes_spam_log",
        r#"
        INSERT OR IGNORE INTO bayes_spam_log (
            chat_id, message_id, user_id, username, message_text, p_spam,
            label, source, action_taken, created_at, legacy_id
        )
        SELECT chat_id, message_id, user_id, COALESCE(username, ''), message_text,
               COALESCE(p_spam, 0), label, source, '',
               COALESCE(created_at, datetime('now')), id
        FROM legacy.bayes_spam_log
        "#,
    )
    .await
    .context("迁移广告记录失败")?;

    finish(tx, apply).await?;
    sqlx::query("DETACH DATABASE legacy")
        .execute(&mut *conn)
        .await
        .context("卸载旧数据库失败")?;
    Ok(LegacyMigrationReport {
        bayes_states,
        bayes_samples,
        spam_records,
        applied: apply,
        ..LegacyMigrationReport::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{connect_bayes, connect_main};
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    async fn legacy_group_fixture(path: &Path) -> Result<()> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        sqlx::query(
            "CREATE TABLE group_config (
                chat_id INTEGER PRIMARY KEY, ai_reply INTEGER, bayes_spam INTEGER,
                bot_guard INTEGER
            )",
        )
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO group_config VALUES (-1001, 0, 1, 0)")
            .execute(&pool)
            .await?;
        sqlx::query(
            "CREATE TABLE warnings (
                chat_id INTEGER, user_id INTEGER, warning_count INTEGER
            )",
        )
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO warnings VALUES (-1001, 42, 3)")
            .execute(&pool)
            .await?;
        sqlx::query(
            "CREATE TABLE ignored_users (
                chat_id INTEGER, user_id INTEGER, ignored_by INTEGER, ignored_at TEXT
            )",
        )
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO ignored_users VALUES (-1001, 43, 9, datetime('now'))")
            .execute(&pool)
            .await?;
        sqlx::query(
            "CREATE TABLE banned_users (
                user_id INTEGER, chat_id INTEGER, reason TEXT, banned_by INTEGER,
                banned_at TEXT, unbanned_at TEXT
            )",
        )
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO banned_users VALUES (44, -1001, 'spam', 9, datetime('now'), NULL)",
        )
        .execute(&pool)
        .await?;
        sqlx::query(
            "CREATE TABLE violations (
                id INTEGER PRIMARY KEY, chat_id INTEGER, user_id INTEGER, username TEXT,
                message_text TEXT, violation_type TEXT, action_taken TEXT, created_at TEXT
            )",
        )
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO violations VALUES (
                1, -1001, 44, 'u', 'bad', 'spam', 'ban', datetime('now')
            )",
        )
        .execute(&pool)
        .await?;
        pool.close().await;
        Ok(())
    }

    async fn legacy_bayes_fixture(path: &Path) -> Result<()> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        sqlx::query(
            "CREATE TABLE bayes_spam_log (
                id INTEGER PRIMARY KEY, chat_id INTEGER, message_id INTEGER, user_id INTEGER,
                username TEXT, message_text TEXT, p_spam REAL, label TEXT, source TEXT,
                created_at TEXT
            )",
        )
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO bayes_spam_log VALUES (
                7, -1001, 8, 44, 'u', 'bad', 0.99, 'spam', 'auto', datetime('now')
            )",
        )
        .execute(&pool)
        .await?;
        pool.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn group_migration_dry_run_then_apply_is_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let legacy = dir.path().join("group_admin.db");
        legacy_group_fixture(&legacy).await.expect("fixture");
        let target_path = dir.path().join("rmiobot.db");
        let target_url = format!("sqlite://{}?mode=rwc", target_path.display());
        let target = connect_main(&target_url).await.expect("target");

        let dry = migrate_group_admin(&target, &legacy, false)
            .await
            .expect("dry run");
        assert!(!dry.applied);
        assert_eq!(dry.group_settings, 1);
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM group_settings")
            .fetch_one(&target)
            .await
            .expect("count");
        assert_eq!(count.0, 0);

        let applied = migrate_group_admin(&target, &legacy, true)
            .await
            .expect("apply");
        assert!(applied.applied);
        assert_eq!(applied.ignored_users, 1);
        assert_eq!(applied.banned_users, 1);
        assert_eq!(applied.violations, 1);
        let row: (i64, i64, i64) = sqlx::query_as(
            "SELECT ai_reply, bayes_enabled, bot_guard_enabled
             FROM group_settings WHERE chat_id = -1001",
        )
        .fetch_one(&target)
        .await
        .expect("settings");
        assert_eq!(row, (0, 1, 0));

        migrate_group_admin(&target, &legacy, true)
            .await
            .expect("second apply");
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM group_settings")
            .fetch_one(&target)
            .await
            .expect("count");
        assert_eq!(count.0, 1);
        let ignored: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM ignored_users")
            .fetch_one(&target)
            .await
            .expect("ignored count");
        let bans: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM moderation_bans")
            .fetch_one(&target)
            .await
            .expect("ban count");
        let violations: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM violations")
            .fetch_one(&target)
            .await
            .expect("violation count");
        assert_eq!((ignored.0, bans.0, violations.0), (1, 1, 1));
    }

    #[tokio::test]
    async fn bayes_spam_log_migration_is_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let legacy = dir.path().join("bayes_spam.db");
        legacy_bayes_fixture(&legacy).await.expect("fixture");
        let target_path = dir.path().join("target_bayes.db");
        let target_url = format!("sqlite://{}?mode=rwc", target_path.display());
        let target = connect_bayes(&target_url).await.expect("target");

        let first = migrate_bayes(&target, &legacy, true)
            .await
            .expect("first migration");
        assert_eq!(first.spam_records, 1);
        migrate_bayes(&target, &legacy, true)
            .await
            .expect("second migration");
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM bayes_spam_log")
            .fetch_one(&target)
            .await
            .expect("count");
        assert_eq!(count.0, 1);
    }
}
