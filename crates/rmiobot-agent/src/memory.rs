use async_trait::async_trait;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersonalMemoryContext {
    /// 可跨 chat 使用、但只属于当前 Telegram user_id 的稳定用户卡。
    pub global: Vec<PersonalMemoryFact>,
    /// 只允许在当前 chat_id 中使用的关系记忆。
    pub chat: Vec<PersonalMemoryFact>,
    /// 该用户的结构化画像 JSON（聚合后的用户卡），注入时以 JSON 块呈现。
    pub profile: Option<String>,
    /// 机器人自身的长期笔记（全局、只读，由运维/开发者维护）。
    pub self_notes: Vec<SelfMemoryFact>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalMemoryFact {
    pub key: String,
    pub content: String,
    /// 自由标签（如 ["地点","饮食"]）。
    pub tags: Vec<String>,
    /// 生效时间（YYYY-MM-DD）；None 表示未知。
    pub valid_from: Option<String>,
}

/// 机器人自身的长期笔记条目（只读，无写入路径）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfMemoryFact {
    pub key: String,
    pub kind: String,
    pub content: String,
}

impl PersonalMemoryContext {
    pub fn is_empty(&self) -> bool {
        self.global.is_empty()
            && self.chat.is_empty()
            && self.profile.is_none()
            && self.self_notes.is_empty()
    }
}

#[async_trait]
pub trait PersonalMemoryProvider: Send + Sync {
    async fn context_for(&self, user_id: i64, chat_id: i64) -> PersonalMemoryContext;
}
