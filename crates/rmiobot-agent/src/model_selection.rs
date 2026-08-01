use async_trait::async_trait;

#[async_trait]
pub trait ModelSelector: Send + Sync {
    async fn selected_model(&self, chat_id: i64) -> Option<String>;

    async fn web_tools_enabled(&self, _chat_id: i64) -> bool {
        true
    }

    async fn moderation_tools_enabled(&self, _chat_id: i64) -> bool {
        false
    }

    async fn system_prompt(&self, _chat_id: i64) -> Option<String> {
        None
    }
}
