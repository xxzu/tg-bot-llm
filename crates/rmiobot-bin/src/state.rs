use rmiobot_agent::LlmRuntime;
use rmiobot_config::AppConfig;
use rmiobot_ml::StickerEmbeddingModel;
use rmiobot_pipeline::{BotConversationStore, ChatPipeline};
use rmiobot_storage::{
    BayesStore, BotGuardRepo, ConversationStore, CueStore, GroupSettingsRepo, MediaLearningStore,
    MessageCacheStore, ModerationRecordsRepo, PersonalMemoryStore, SessionSettingsRepo,
    SpamWarningsRepo,
};
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub llm: LlmRuntime,
    pub pipeline: Arc<ChatPipeline>,
    pub bot_conversations: Arc<BotConversationStore>,
    pub groups: GroupSettingsRepo,
    pub bayes: BayesStore,
    pub warnings: SpamWarningsRepo,
    pub moderation: ModerationRecordsRepo,
    pub bot_guard: BotGuardRepo,
    pub conversations: ConversationStore,
    pub personal_memories: PersonalMemoryStore,
    pub message_cache: MessageCacheStore,
    pub media_learning: MediaLearningStore,
    pub sticker_embeddings: Option<Arc<dyn StickerEmbeddingModel>>,
    pub rag: Option<Arc<crate::rag::RagRuntime>>,
    pub sessions: SessionSettingsRepo,
    pub cues: CueStore,
    pub throttle: Arc<crate::throttle::ChatThrottle>,
    pub menu_sessions: Arc<crate::menu_session::MenuSessionManager>,
}
