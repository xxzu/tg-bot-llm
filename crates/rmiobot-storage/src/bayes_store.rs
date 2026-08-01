use anyhow::Result;
use rmiobot_spam::{
    scope_for_chat, BayesSpamConfig, BayesSpamDetector, ClassifierState, SCOPE_GLOBAL,
};
use sqlx::SqlitePool;
use std::sync::Arc;

pub const SPAM_LABEL_MAYBE: &str = "maybe_spam";
pub const SPAM_LABEL_SPAM: &str = "spam";
pub const SPAM_LABEL_HAM: &str = "ham";

#[derive(Debug, Clone, PartialEq)]
pub struct SpamRecord {
    pub id: i64,
    pub chat_id: i64,
    pub message_id: Option<i32>,
    pub user_id: Option<i64>,
    pub username: String,
    pub message_text: String,
    pub p_spam: f64,
    pub label: String,
    pub source: String,
    pub action_taken: String,
    pub created_at: String,
}

#[derive(Clone)]
pub struct BayesStore {
    pool: SqlitePool,
    detector: Arc<BayesSpamDetector>,
}

impl BayesStore {
    pub fn new(pool: SqlitePool, config: BayesSpamConfig) -> Self {
        let detector = Arc::new(BayesSpamDetector::new(config));
        Self { pool, detector }
    }

    pub fn detector(&self) -> Arc<BayesSpamDetector> {
        Arc::clone(&self.detector)
    }

    pub async fn ensure_ready(&self, chat_id: i64) -> Result<()> {
        self.seed_if_empty(SCOPE_GLOBAL).await?;
        self.seed_if_empty(&scope_for_chat(chat_id)).await?;
        Ok(())
    }

    pub async fn load_into_detector(&self, chat_id: i64) -> Result<()> {
        self.load_scope(SCOPE_GLOBAL).await?;
        self.load_scope(&scope_for_chat(chat_id)).await?;
        self.ensure_ready(chat_id).await
    }

    async fn load_scope(&self, scope: &str) -> Result<()> {
        let row: Option<(String, String, i64, i64, i64, i64, i64)> = sqlx::query_as(
            r#"
            SELECT spam_counts, ham_counts, total_spam_words, total_ham_words,
                   total_spam_messages, total_ham_messages, vocabulary_size
            FROM bayes_classifier_state WHERE scope = ?
            "#,
        )
        .bind(scope)
        .fetch_optional(&self.pool)
        .await?;

        if let Some((spam_json, ham_json, tsw, thw, tsm, thm, vocab)) = row {
            let state = ClassifierState {
                spam_counts: serde_json::from_str(&spam_json).unwrap_or_default(),
                ham_counts: serde_json::from_str(&ham_json).unwrap_or_default(),
                total_spam_words: tsw as u32,
                total_ham_words: thw as u32,
                total_spam_messages: tsm as u32,
                total_ham_messages: thm as u32,
                vocabulary_size: vocab as u32,
            };
            self.detector.restore_state(scope, state);
        }

        let samples: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT content_hash, scope, training_target, label FROM bayes_trained_samples WHERE scope = ?",
        )
        .bind(scope)
        .fetch_all(&self.pool)
        .await?;

        for (hash, scope_s, target, label) in samples {
            self.detector
                .restore_sample_label(&hash, &scope_s, &target, &label);
        }

        Ok(())
    }

    async fn save_scope(&self, scope: &str) -> Result<()> {
        let state = self.detector.export_state(scope);
        sqlx::query(
            r#"
            INSERT INTO bayes_classifier_state (
                scope, spam_counts, ham_counts,
                total_spam_words, total_ham_words,
                total_spam_messages, total_ham_messages, vocabulary_size, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, datetime('now'))
            ON CONFLICT(scope) DO UPDATE SET
                spam_counts = excluded.spam_counts,
                ham_counts = excluded.ham_counts,
                total_spam_words = excluded.total_spam_words,
                total_ham_words = excluded.total_ham_words,
                total_spam_messages = excluded.total_spam_messages,
                total_ham_messages = excluded.total_ham_messages,
                vocabulary_size = excluded.vocabulary_size,
                updated_at = datetime('now')
            "#,
        )
        .bind(scope)
        .bind(serde_json::to_string(&state.spam_counts)?)
        .bind(serde_json::to_string(&state.ham_counts)?)
        .bind(state.total_spam_words as i64)
        .bind(state.total_ham_words as i64)
        .bind(state.total_spam_messages as i64)
        .bind(state.total_ham_messages as i64)
        .bind(state.vocabulary_size as i64)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn seed_if_empty(&self, scope: &str) -> Result<()> {
        let state = self.detector.export_state(scope);
        if state.total_spam_messages > 0 && state.total_ham_messages > 0 {
            return Ok(());
        }
        self.detector.ensure_ready(if scope == SCOPE_GLOBAL {
            0
        } else {
            scope
                .strip_prefix("chat:")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0)
        });
        self.save_scope(scope).await?;
        Ok(())
    }

    pub async fn train_spam(
        &self,
        text: &str,
        chat_id: Option<i64>,
        user_id: Option<i64>,
    ) -> Result<()> {
        let scope = scope_for_chat(chat_id.unwrap_or(0));
        self.detector.train_spam(text, chat_id);
        self.persist_sample(text, &scope, "spam", chat_id, user_id)
            .await?;
        self.save_scope(&scope).await?;
        if scope != SCOPE_GLOBAL {
            self.save_scope(SCOPE_GLOBAL).await?;
        }
        Ok(())
    }

    pub async fn train_ham(
        &self,
        text: &str,
        chat_id: Option<i64>,
        user_id: Option<i64>,
    ) -> Result<()> {
        let scope = scope_for_chat(chat_id.unwrap_or(0));
        self.detector.train_ham(text, chat_id);
        self.persist_sample(text, &scope, "ham", chat_id, user_id)
            .await?;
        self.save_scope(&scope).await?;
        if scope != SCOPE_GLOBAL {
            self.save_scope(SCOPE_GLOBAL).await?;
        }
        Ok(())
    }

    async fn persist_sample(
        &self,
        text: &str,
        scope: &str,
        label: &str,
        chat_id: Option<i64>,
        user_id: Option<i64>,
    ) -> Result<()> {
        let hash = rmiobot_spam::content_hash(text);
        sqlx::query(
            r#"
            INSERT INTO bayes_trained_samples (
                content_hash, scope, training_target, message_text, label, chat_id, user_id
            ) VALUES (?, ?, 'message_content', ?, ?, ?, ?)
            ON CONFLICT(content_hash, scope, training_target) DO UPDATE SET
                label = excluded.label,
                message_text = excluded.message_text,
                chat_id = excluded.chat_id,
                user_id = excluded.user_id,
                created_at = datetime('now')
            "#,
        )
        .bind(&hash)
        .bind(scope)
        .bind(text)
        .bind(label)
        .bind(chat_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn record_spam(
        &self,
        chat_id: i64,
        message_id: Option<i32>,
        user_id: Option<i64>,
        username: &str,
        message_text: &str,
        p_spam: f64,
        label: &str,
        source: &str,
        action_taken: &str,
    ) -> Result<i64> {
        let text: String = message_text.chars().take(2000).collect();
        let result = sqlx::query(
            r#"
            INSERT INTO bayes_spam_log (
                chat_id, message_id, user_id, username, message_text,
                p_spam, label, source, action_taken
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .bind(username)
        .bind(text)
        .bind(p_spam.clamp(0.0, 1.0))
        .bind(label)
        .bind(source)
        .bind(action_taken)
        .execute(&self.pool)
        .await?;
        Ok(result.last_insert_rowid())
    }

    pub async fn list_spam(&self, chat_id: i64, limit: u32) -> Result<Vec<SpamRecord>> {
        Ok(sqlx::query_as::<
            _,
            (
                i64,
                i64,
                Option<i32>,
                Option<i64>,
                String,
                String,
                f64,
                String,
                String,
                String,
                String,
            ),
        >(
            r#"
            SELECT id, chat_id, message_id, user_id, username, message_text,
                   p_spam, label, source, action_taken, created_at
            FROM bayes_spam_log
            WHERE chat_id = ? AND label IN ('maybe_spam', 'spam')
            ORDER BY created_at DESC, id DESC
            LIMIT ?
            "#,
        )
        .bind(chat_id)
        .bind(limit.clamp(1, 20))
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(
            |(
                id,
                chat_id,
                message_id,
                user_id,
                username,
                message_text,
                p_spam,
                label,
                source,
                action_taken,
                created_at,
            )| SpamRecord {
                id,
                chat_id,
                message_id,
                user_id,
                username,
                message_text,
                p_spam,
                label,
                source,
                action_taken,
                created_at,
            },
        )
        .collect())
    }

    pub async fn mark_spam_record_ham(
        &self,
        record_id: i64,
        chat_id: i64,
    ) -> Result<Option<String>> {
        let mut tx = self.pool.begin().await?;
        let row: Option<(String,)> =
            sqlx::query_as("SELECT message_text FROM bayes_spam_log WHERE id = ? AND chat_id = ?")
                .bind(record_id)
                .bind(chat_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((text,)) = row else {
            tx.rollback().await?;
            return Ok(None);
        };
        sqlx::query(
            "UPDATE bayes_spam_log SET label='ham', source='markham' WHERE id = ? AND chat_id = ?",
        )
        .bind(record_id)
        .bind(chat_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::{connect_bayes, in_memory_bayes_url};

    #[tokio::test]
    async fn train_spam_persists_and_classifies() {
        let url = in_memory_bayes_url("bayes_train");
        let pool = connect_bayes(&url).await.expect("connect");
        let store = BayesStore::new(pool, BayesSpamConfig::default());
        store.ensure_ready(1).await.expect("ready");
        store
            .train_spam("独家优惠限时加微信刷单", Some(1), Some(10))
            .await
            .expect("train");
        let det = store.detector();
        let r = det.classify_message("独家优惠限时加微信刷单赚钱", 1, "");
        assert!(r.is_spam);
    }

    #[tokio::test]
    async fn spam_log_roundtrip_and_mark_ham() {
        let url = in_memory_bayes_url("bayes_spam_log");
        let pool = connect_bayes(&url).await.expect("connect");
        let store = BayesStore::new(pool, BayesSpamConfig::default());
        let id = store
            .record_spam(
                1,
                Some(2),
                Some(3),
                "user",
                "广告正文",
                0.99,
                SPAM_LABEL_SPAM,
                "auto",
                "delete",
            )
            .await
            .expect("record");
        assert_eq!(store.list_spam(1, 10).await.expect("list").len(), 1);
        assert_eq!(
            store.mark_spam_record_ham(id, 1).await.expect("mark"),
            Some("广告正文".into())
        );
        assert!(store.list_spam(1, 10).await.expect("list").is_empty());
    }
}
