//! storage 支持的历史提供者：把 `ConversationStore` 适配为 agent 的 `HistoryProvider`。

use async_trait::async_trait;
use rmiobot_agent::{
    HistoryProvider, HistorySearchQuery, HistorySearchResult, HistoryTurn, ModelSelector,
};
use rmiobot_storage::{
    ConversationStore, GroupSettingsRepo, MessageCacheStore, RagSearchFilter, SessionSettingsRepo,
    ROLE_ASSISTANT,
};
use tracing::warn;

pub struct StorageHistory {
    store: ConversationStore,
    message_cache: MessageCacheStore,
    rag: Option<std::sync::Arc<crate::rag::RagRuntime>>,
}

pub struct StorageModelSelector {
    sessions: SessionSettingsRepo,
    groups: GroupSettingsRepo,
}

impl StorageModelSelector {
    pub fn new(sessions: SessionSettingsRepo, groups: GroupSettingsRepo) -> Self {
        Self { sessions, groups }
    }
}

#[async_trait]
impl ModelSelector for StorageModelSelector {
    async fn selected_model(&self, chat_id: i64) -> Option<String> {
        self.sessions.selected_model(chat_id).await.ok().flatten()
    }

    async fn web_tools_enabled(&self, chat_id: i64) -> bool {
        if chat_id >= 0 {
            return true;
        }
        self.groups
            .get(chat_id)
            .await
            .map(|settings| settings.agent_web_tools_enabled)
            .unwrap_or(false)
    }

    async fn moderation_tools_enabled(&self, chat_id: i64) -> bool {
        if chat_id >= 0 {
            return false;
        }
        self.groups
            .get(chat_id)
            .await
            .map(|settings| settings.ai_mod_tools_enabled)
            .unwrap_or(false)
    }

    async fn system_prompt(&self, chat_id: i64) -> Option<String> {
        self.sessions.system_prompt(chat_id).await.ok().flatten()
    }
}

impl StorageHistory {
    pub fn new(
        store: ConversationStore,
        message_cache: MessageCacheStore,
        rag: Option<std::sync::Arc<crate::rag::RagRuntime>>,
    ) -> Self {
        Self {
            store,
            message_cache,
            rag,
        }
    }
}

#[async_trait]
impl HistoryProvider for StorageHistory {
    async fn recent_history(&self, chat_id: i64, max_messages: u32) -> Vec<HistoryTurn> {
        match self.store.recent(chat_id, max_messages).await {
            Ok(msgs) => msgs
                .into_iter()
                .map(|m| HistoryTurn {
                    // OpenAI 仅识别 user/assistant/system；统一非 assistant 归为 user。
                    role: if m.role == ROLE_ASSISTANT {
                        "assistant".to_string()
                    } else {
                        "user".to_string()
                    },
                    content: m.content,
                })
                .collect(),
            Err(e) => {
                warn!(?e, chat_id, "读取会话历史失败");
                Vec::new()
            }
        }
    }

    async fn search_history(
        &self,
        chat_id: i64,
        query: &HistorySearchQuery,
    ) -> Vec<HistorySearchResult> {
        if let Some(rag) = &self.rag {
            let filter = RagSearchFilter {
                user_id: query.user_id,
                username: query.username.clone(),
                since: query.since.clone(),
                until: query.until.clone(),
            };
            return rag
                .search(
                    chat_id,
                    &query.query,
                    &filter,
                    query.limit as usize,
                    query.offset as usize,
                )
                .await
                .into_iter()
                .map(|message| HistorySearchResult {
                    message_id: message.message_id,
                    user_id: message.user_id,
                    username: message.username,
                    text: message.message_text,
                    created_at: message.created_at,
                })
                .collect();
        }
        if query.user_id.is_some()
            || query.username.is_some()
            || query.since.is_some()
            || query.until.is_some()
            || query.offset > 0
        {
            warn!(chat_id, "RAG 未启用，结构化群历史过滤不可用");
            return Vec::new();
        }
        match self
            .message_cache
            .search(chat_id, &query.query, query.limit)
            .await
        {
            Ok(messages) => messages
                .into_iter()
                .map(|message| HistorySearchResult {
                    message_id: message.message_id,
                    user_id: message.user_id,
                    username: message.username,
                    text: message.message_text,
                    created_at: message.created_at,
                })
                .collect(),
            Err(error) => {
                warn!(?error, chat_id, "搜索群历史失败");
                Vec::new()
            }
        }
    }
}
