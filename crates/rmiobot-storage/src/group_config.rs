use anyhow::Result;
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupSettings {
    pub chat_id: i64,
    pub ai_reply: bool,
    pub bayes_enabled: bool,
    pub bot_guard_enabled: bool,
    pub reply_to_bots_enabled: bool,
    pub ai_mod_tools_enabled: bool,
    pub vl_image_mod_enabled: bool,
    pub delete_service_messages_enabled: bool,
    pub agent_web_tools_enabled: bool,
}

impl GroupSettings {
    pub fn defaults(chat_id: i64) -> Self {
        Self {
            chat_id,
            ai_reply: true,
            bayes_enabled: true,
            bot_guard_enabled: true,
            reply_to_bots_enabled: true,
            ai_mod_tools_enabled: false,
            vl_image_mod_enabled: false,
            delete_service_messages_enabled: false,
            agent_web_tools_enabled: true,
        }
    }
}

#[derive(sqlx::FromRow)]
struct GroupSettingsRow {
    ai_reply: i64,
    bayes_enabled: i64,
    bot_guard_enabled: i64,
    ai_mod_tools_enabled: i64,
    vl_image_mod_enabled: i64,
    delete_service_messages_enabled: i64,
    agent_web_tools_enabled: i64,
    reply_to_bots_enabled: i64,
}

#[derive(Clone)]
pub struct GroupSettingsRepo {
    pool: SqlitePool,
    cache: Arc<RwLock<HashMap<i64, GroupSettings>>>,
}

impl GroupSettingsRepo {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn get(&self, chat_id: i64) -> Result<GroupSettings> {
        if let Some(cached) = self.cache.read().await.get(&chat_id).cloned() {
            return Ok(cached);
        }

        let row = sqlx::query_as::<_, GroupSettingsRow>(
            r#"
            SELECT ai_reply, bayes_enabled, bot_guard_enabled, ai_mod_tools_enabled,
                   vl_image_mod_enabled, delete_service_messages_enabled, agent_web_tools_enabled,
                   reply_to_bots_enabled
            FROM group_settings WHERE chat_id = ?
            "#,
        )
        .bind(chat_id)
        .fetch_optional(&self.pool)
        .await?;

        let settings = match row {
            Some(row) => GroupSettings {
                chat_id,
                ai_reply: row.ai_reply != 0,
                bayes_enabled: row.bayes_enabled != 0,
                bot_guard_enabled: row.bot_guard_enabled != 0,
                reply_to_bots_enabled: row.reply_to_bots_enabled != 0,
                ai_mod_tools_enabled: row.ai_mod_tools_enabled != 0,
                vl_image_mod_enabled: row.vl_image_mod_enabled != 0,
                delete_service_messages_enabled: row.delete_service_messages_enabled != 0,
                agent_web_tools_enabled: row.agent_web_tools_enabled != 0,
            },
            None => GroupSettings::defaults(chat_id),
        };

        self.cache.write().await.insert(chat_id, settings.clone());
        Ok(settings)
    }

    pub async fn save(&self, settings: &GroupSettings) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO group_settings (
                chat_id, ai_reply, bayes_enabled, bot_guard_enabled, ai_mod_tools_enabled,
                vl_image_mod_enabled, delete_service_messages_enabled, agent_web_tools_enabled,
                reply_to_bots_enabled, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, datetime('now'))
            ON CONFLICT(chat_id) DO UPDATE SET
                ai_reply = excluded.ai_reply,
                bayes_enabled = excluded.bayes_enabled,
                bot_guard_enabled = excluded.bot_guard_enabled,
                ai_mod_tools_enabled = excluded.ai_mod_tools_enabled,
                vl_image_mod_enabled = excluded.vl_image_mod_enabled,
                delete_service_messages_enabled = excluded.delete_service_messages_enabled,
                agent_web_tools_enabled = excluded.agent_web_tools_enabled,
                reply_to_bots_enabled = excluded.reply_to_bots_enabled,
                updated_at = datetime('now')
            "#,
        )
        .bind(settings.chat_id)
        .bind(settings.ai_reply as i64)
        .bind(settings.bayes_enabled as i64)
        .bind(settings.bot_guard_enabled as i64)
        .bind(settings.ai_mod_tools_enabled as i64)
        .bind(settings.vl_image_mod_enabled as i64)
        .bind(settings.delete_service_messages_enabled as i64)
        .bind(settings.agent_web_tools_enabled as i64)
        .bind(settings.reply_to_bots_enabled as i64)
        .execute(&self.pool)
        .await?;

        self.cache
            .write()
            .await
            .insert(settings.chat_id, settings.clone());
        Ok(())
    }

    pub async fn toggle_ai_reply(&self, chat_id: i64) -> Result<GroupSettings> {
        let mut settings = self.get(chat_id).await?;
        settings.ai_reply = !settings.ai_reply;
        self.save(&settings).await?;
        Ok(settings)
    }

    pub async fn toggle_bot_guard(&self, chat_id: i64) -> Result<GroupSettings> {
        let mut settings = self.get(chat_id).await?;
        settings.bot_guard_enabled = !settings.bot_guard_enabled;
        self.save(&settings).await?;
        Ok(settings)
    }

    pub async fn toggle_reply_to_bots(&self, chat_id: i64) -> Result<GroupSettings> {
        let mut settings = self.get(chat_id).await?;
        settings.reply_to_bots_enabled = !settings.reply_to_bots_enabled;
        self.save(&settings).await?;
        Ok(settings)
    }

    pub async fn toggle_ai_mod_tools(&self, chat_id: i64) -> Result<GroupSettings> {
        let mut settings = self.get(chat_id).await?;
        settings.ai_mod_tools_enabled = !settings.ai_mod_tools_enabled;
        self.save(&settings).await?;
        Ok(settings)
    }

    pub async fn toggle_vl_image_mod(&self, chat_id: i64) -> Result<GroupSettings> {
        let mut settings = self.get(chat_id).await?;
        settings.vl_image_mod_enabled = !settings.vl_image_mod_enabled;
        self.save(&settings).await?;
        Ok(settings)
    }

    pub async fn toggle_delete_service_messages(&self, chat_id: i64) -> Result<GroupSettings> {
        let mut settings = self.get(chat_id).await?;
        settings.delete_service_messages_enabled = !settings.delete_service_messages_enabled;
        self.save(&settings).await?;
        Ok(settings)
    }

    pub async fn toggle_agent_web_tools(&self, chat_id: i64) -> Result<GroupSettings> {
        let mut settings = self.get(chat_id).await?;
        settings.agent_web_tools_enabled = !settings.agent_web_tools_enabled;
        self.save(&settings).await?;
        Ok(settings)
    }

    pub async fn is_ai_reply_enabled(&self, chat_id: i64) -> Result<bool> {
        Ok(self.get(chat_id).await?.ai_reply)
    }

    pub async fn is_bayes_enabled(&self, chat_id: i64) -> Result<bool> {
        Ok(self.get(chat_id).await?.bayes_enabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::{connect_main, in_memory_main_url};

    #[tokio::test]
    async fn defaults_when_missing() {
        let url = in_memory_main_url("group_cfg_default");
        let pool = connect_main(&url).await.expect("connect");
        let repo = GroupSettingsRepo::new(pool);
        let cfg = repo.get(42).await.expect("get");
        assert!(cfg.ai_reply);
        assert!(cfg.bayes_enabled);
        assert!(cfg.reply_to_bots_enabled);
    }

    #[tokio::test]
    async fn toggle_persists() {
        let url = in_memory_main_url("group_cfg_toggle");
        let pool = connect_main(&url).await.expect("connect");
        let repo = GroupSettingsRepo::new(pool);
        let cfg = repo.toggle_ai_reply(99).await.expect("toggle");
        assert!(!cfg.ai_reply);
        let cfg2 = repo.get(99).await.expect("get");
        assert!(!cfg2.ai_reply);
    }

    #[tokio::test]
    async fn toggle_bot_guard_persists() {
        let url = in_memory_main_url("group_cfg_guard");
        let pool = connect_main(&url).await.expect("connect");
        let repo = GroupSettingsRepo::new(pool);
        let cfg = repo.toggle_bot_guard(77).await.expect("toggle");
        assert!(!cfg.bot_guard_enabled);
        let cfg2 = repo.get(77).await.expect("get");
        assert!(!cfg2.bot_guard_enabled);
    }

    #[tokio::test]
    async fn toggle_reply_to_bots_persists() {
        let url = in_memory_main_url("group_cfg_reply_to_bots");
        let pool = connect_main(&url).await.expect("connect");
        let repo = GroupSettingsRepo::new(pool);
        let cfg = repo.toggle_reply_to_bots(88).await.expect("toggle");
        assert!(!cfg.reply_to_bots_enabled);
        let cfg2 = repo.get(88).await.expect("get");
        assert!(!cfg2.reply_to_bots_enabled);
    }
}
