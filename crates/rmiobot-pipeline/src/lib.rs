#![deny(unused_must_use)]

pub mod bot_conversation;
pub mod bot_guard;
pub mod context;
pub mod dispatch;
pub mod follow_up;
pub mod output_policy;
pub mod pipeline;
pub mod pre_gate;
pub mod present;
pub mod simple_reply;
pub mod spam_enforcement;
pub mod stream;
pub mod trigger;
pub mod truncate;

pub use bot_conversation::{BotConversationStore, BotConversationTurn, BOT_CONVERSATION_MAX_TURNS};
pub use context::build_incoming_context;
pub use dispatch::{LlmInvoker, MockLlmInvoker};
pub use follow_up::FollowUpStore;
pub use pipeline::ChatPipeline;
pub use pre_gate::{classify_for_pre_gate, PreGateDeps, PreGateMessageOpts};
pub use present::present_plan;
pub use simple_reply::{match_simple_reply, match_simple_reply_with_rng};
pub use spam_enforcement::{decide_spam_enforcement, EscalateAction, SpamEnforcementDecision};
pub use stream::{
    ensure_telegram_text, needs_finalize_split, should_edit_stream, split_for_stream,
    stream_preview,
};
pub use trigger::{classify_trigger, is_explicit_wake};
pub use truncate::limit_reply;
