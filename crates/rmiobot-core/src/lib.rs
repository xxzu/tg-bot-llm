#![deny(unused_must_use)]

pub mod error;
pub mod judge;
pub mod plugin;
pub mod types;

pub use error::{AgentError, LlmError, MlError, PipelineError};
pub use judge::{FailOpenJudge, FollowUpJudge, FollowUpJudgeInput, JudgeSource, RelevanceVerdict};
pub use plugin::{AgentTool, Plugin, PluginContext, ToolContext};
pub use types::{
    AdminState, BotLastReply, ChatType, DispatchResult, IncomingChatContext, PipelineOutcome,
    ReplyDeliveryMode, TriggerDecision, TriggerKind, TrustedChatContext,
};
