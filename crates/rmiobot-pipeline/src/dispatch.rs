use async_trait::async_trait;
use rmiobot_core::{DispatchResult, IncomingChatContext, ReplyDeliveryMode};
use tokio::sync::mpsc;

#[async_trait]
pub trait LlmInvoker: Send + Sync {
    async fn invoke(&self, ctx: &IncomingChatContext) -> DispatchResult;

    async fn invoke_stream(
        &self,
        ctx: &IncomingChatContext,
        stream_tx: Option<mpsc::Sender<String>>,
    ) -> DispatchResult {
        drop(stream_tx);
        self.invoke(ctx).await
    }
}

/// Mock invoker for pipeline tests.
pub struct MockLlmInvoker {
    response: String,
}

impl MockLlmInvoker {
    pub fn new(response: impl Into<String>) -> Self {
        Self {
            response: response.into(),
        }
    }

    pub fn echo(prefix: &str) -> Self {
        Self {
            response: prefix.to_string(),
        }
    }
}

#[async_trait]
impl LlmInvoker for MockLlmInvoker {
    async fn invoke(&self, ctx: &IncomingChatContext) -> DispatchResult {
        let text = if self.response.is_empty() {
            format!("echo: {}", ctx.message_text)
        } else {
            self.response.clone()
        };
        DispatchResult {
            response_text: text.clone(),
            delivery_mode: ReplyDeliveryMode::MultiSegment,
            mod_note: None,
            error: None,
            full_output: text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmiobot_core::{ChatType, TriggerKind};

    fn sample_ctx() -> IncomingChatContext {
        IncomingChatContext {
            user_id: 1,
            sender_name: None,
            sender_username: None,
            chat_id: 100,
            chat_type: ChatType::Supergroup,
            trusted_chat: None,
            message_id: 1,
            message_text: "test".into(),
            reply_to_message_id: None,
            reply_to_user_id: None,
            reply_to_sender_name: None,
            reply_to_message_text: None,
            operator_is_anonymous_admin: false,
            has_voice: false,
            is_reply_to_bot: false,
            is_mention: true,
            has_wake_word: false,
            has_nickname_wake: false,
            is_follow_up: false,
            trigger_kind: TriggerKind::Explicit,
        }
    }

    #[tokio::test]
    async fn mock_dispatcher_returns_response() {
        let d = MockLlmInvoker::new("mock reply");
        let result = d.invoke(&sample_ctx()).await;
        assert_eq!(result.response_text, "mock reply");
    }
}
