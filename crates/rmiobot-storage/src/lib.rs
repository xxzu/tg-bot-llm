#![deny(unused_must_use)]

mod bayes_store;
mod bot_guard;
mod conversation;
mod cue_store;
mod group_config;
mod legacy_migration;
mod media_learning;
mod message_cache;
mod moderation_records;
mod personal_memory;
mod pool;
mod proactive_store;
mod rag_store;
mod self_memory;
mod session_settings;
mod spam_warnings;

pub use bayes_store::{BayesStore, SpamRecord, SPAM_LABEL_HAM, SPAM_LABEL_MAYBE, SPAM_LABEL_SPAM};
pub use bot_guard::{
    BotGuardPendingRow, BotGuardRepo, STATUS_CLEARED, STATUS_FAILED, STATUS_LEFT, STATUS_MUTED,
    STATUS_PENDING, STATUS_PROMOTED,
};
pub use conversation::{ConversationMessage, ConversationStore, ROLE_ASSISTANT, ROLE_USER};
pub use cue_store::{
    Cue, CueStore, DEFAULT_TTL_DAYS, MAX_REPLY_CHARS, MAX_TRIGGER_CHARS, MIN_TRIGGER_CHARS,
};
pub use group_config::{GroupSettings, GroupSettingsRepo};
pub use legacy_migration::{
    backup_sqlite, migrate_bayes, migrate_group_admin, LegacyMigrationReport,
};
pub use media_learning::{
    available_candidates, pick_sticker, ImportedSticker, LearnedSticker, MediaLearningStore,
    StickerCandidate, StickerImportOutcome, StickerLearningCandidate, StickerLibraryStats,
    StickerUsageRow, STICKER_CANDIDATE_LIMIT, STICKER_PICK_POOL, STICKER_SOURCE_COLLECTED,
    STICKER_SOURCE_IMPORTED,
};
pub use message_cache::{CachedMessage, KnownGroupMember, MessageCacheStore};
pub use moderation_records::{ActiveBan, IgnoredUser, ModerationRecordsRepo, ViolationStats};
pub use personal_memory::{
    ForgetReport, MemoryScope, PersonalMemoryEntry, PersonalMemoryListItem, PersonalMemoryListing,
    PersonalMemoryMutation, PersonalMemorySnapshot, PersonalMemoryStore, GLOBAL_MEMORY_SCOPE,
};
pub use pool::{connect_all, connect_bayes, connect_main, StoragePools};
pub use proactive_store::{ChatActivity, ProactiveState, ProactiveStore};
pub use rag_store::{
    RagChunk, RagSearchFilter, RagSearchHit, RagStore, RAG_STATUS_FAILED, RAG_STATUS_PENDING,
    RAG_STATUS_READY,
};
pub use self_memory::{SelfMemoryEntry, SelfMemoryStore};
pub use session_settings::SessionSettingsRepo;
pub use spam_warnings::SpamWarningsRepo;
