use async_trait::async_trait;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersonalMemoryContext {
    /// 可跨 chat 使用、但只属于当前 Telegram user_id 的稳定用户卡。
    pub global: Vec<PersonalMemoryFact>,
    /// 只允许在当前 chat_id 中使用的关系记忆。
    pub chat: Vec<PersonalMemoryFact>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalMemoryFact {
    pub key: String,
    pub content: String,
}

impl PersonalMemoryContext {
    pub fn is_empty(&self) -> bool {
        self.global.is_empty() && self.chat.is_empty()
    }
}

#[async_trait]
pub trait PersonalMemoryProvider: Send + Sync {
    async fn context_for(&self, user_id: i64, chat_id: i64) -> PersonalMemoryContext;
}
