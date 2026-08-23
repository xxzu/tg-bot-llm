use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatType {
    Private,
    Group,
    Supergroup,
    Channel,
}

impl ChatType {
    pub fn is_group_like(self) -> bool {
        matches!(self, ChatType::Group | ChatType::Supergroup)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ChatType::Private => "private",
            ChatType::Group => "group",
            ChatType::Supergroup => "supergroup",
            ChatType::Channel => "channel",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    #[default]
    None,
    Explicit,
    FollowUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerDecision {
    pub kind: TriggerKind,
}

impl TriggerDecision {
    pub fn none() -> Self {
        Self {
            kind: TriggerKind::None,
        }
    }

    pub fn explicit() -> Self {
        Self {
            kind: TriggerKind::Explicit,
        }
    }

    pub fn follow_up() -> Self {
        Self {
            kind: TriggerKind::FollowUp,
        }
    }

    pub fn should_handle(self) -> bool {
        self.kind != TriggerKind::None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingChatContext {
    pub user_id: i64,
    /// 当前消息发送者的 Telegram display name；属于不可信展示文本。
    #[serde(default)]
    pub sender_name: Option<String>,
    /// 当前消息发送者的 Telegram username（不含 @）；属于不可信展示文本。
    #[serde(default)]
    pub sender_username: Option<String>,
    pub chat_id: i64,
    pub chat_type: ChatType,
    /// Telegram API 与本地运行时提供的可信群环境；查询失败时字段保持 unknown。
    #[serde(default)]
    pub trusted_chat: Option<TrustedChatContext>,
    pub message_id: i32,
    pub message_text: String,
    pub reply_to_message_id: Option<i32>,
    pub reply_to_user_id: Option<i64>,
    /// 被回复消息的可读发送者名称，仅用于当前一次模型请求。
    #[serde(default)]
    pub reply_to_sender_name: Option<String>,
    /// 被回复消息的文本、caption 或媒体占位符，仅用于当前一次模型请求。
    #[serde(default)]
    pub reply_to_message_text: Option<String>,
    /// Telegram 已证明该消息由当前群的匿名管理员身份发出。
    pub operator_is_anonymous_admin: bool,
    pub has_voice: bool,
    pub is_reply_to_bot: bool,
    pub is_mention: bool,
    pub has_wake_word: bool,
    pub has_nickname_wake: bool,
    pub is_follow_up: bool,
    pub trigger_kind: TriggerKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AdminState {
    #[default]
    Unknown,
    NonAdministrator,
    Administrator,
    Owner,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TrustedChatContext {
    /// 群标题来自 Telegram，但仍是群成员可编辑的不可信展示文本。
    pub title: Option<String>,
    pub bot_admin_state: AdminState,
    pub bot_can_delete_messages: Option<bool>,
    pub bot_can_restrict_members: Option<bool>,
    pub requester_admin_state: AdminState,
}

impl IncomingChatContext {
    pub fn with_trigger(mut self, kind: TriggerKind) -> Self {
        self.trigger_kind = kind;
        self.is_follow_up = kind == TriggerKind::FollowUp;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotLastReply {
    pub chat_id: i64,
    pub message_id: i32,
    pub reply_to_user_id: i64,
    pub original_user_message: String,
    pub reply_text: String,
    pub full_output: String,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReplyDeliveryMode {
    #[default]
    None,
    Stream,
    StreamAlreadySent,
    MultiSegment,
    PlaceholderThenEdit,
    VoiceOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PipelineOutcome {
    pub handled: bool,
    pub response_text: Option<String>,
    pub trigger_kind: TriggerKind,
    pub delivery_mode: ReplyDeliveryMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchResult {
    pub response_text: String,
    pub delivery_mode: ReplyDeliveryMode,
    pub mod_note: Option<String>,
    pub error: Option<String>,
    pub full_output: String,
}
