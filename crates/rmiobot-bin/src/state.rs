use rmiobot_agent::OpenAiClient;
use rmiobot_config::AppConfig;
use rmiobot_pipeline::ChatPipeline;
use rmiobot_storage::{
    BayesStore, BotGuardRepo, ConversationStore, GroupSettingsRepo, MessageCacheStore,
    ModerationRecordsRepo, SessionSettingsRepo, SpamWarningsRepo,
};
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub agent_client: OpenAiClient,
    pub pipeline: Arc<ChatPipeline>,
    pub groups: GroupSettingsRepo,
    pub bayes: BayesStore,
    pub warnings: SpamWarningsRepo,
    pub moderation: ModerationRecordsRepo,
    pub bot_guard: BotGuardRepo,
    pub conversations: ConversationStore,
    pub message_cache: MessageCacheStore,
    pub rag: Option<Arc<crate::rag::RagRuntime>>,
    pub sessions: SessionSettingsRepo,
    pub throttle: Arc<crate::throttle::ChatThrottle>,
    pub menu_sessions: Arc<crate::menu_session::MenuSessionManager>,
}
