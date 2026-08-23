use rmiobot_config::PerformanceConfig;
use rmiobot_core::{ChatType, IncomingChatContext, TriggerKind};

use crate::trigger::{classify_trigger, has_nickname_wake, has_wake_word};

#[allow(clippy::too_many_arguments)]
pub fn build_incoming_context(
    user_id: i64,
    sender_name: Option<String>,
    sender_username: Option<String>,
    chat_id: i64,
    chat_type: ChatType,
    message_id: i32,
    raw_text: &str,
    reply_to_message_id: Option<i32>,
    reply_to_user_id: Option<i64>,
    reply_to_sender_name: Option<String>,
    reply_to_message_text: Option<String>,
    operator_is_anonymous_admin: bool,
    has_voice: bool,
    is_reply_to_bot: bool,
    is_mention: bool,
    perf: &PerformanceConfig,
) -> IncomingChatContext {
    let message_text = raw_text.trim().to_string();
    let has_wake = has_wake_word(raw_text);
    let has_nick = has_nickname_wake(raw_text, &perf.bot_nickname);

    let mut ctx = IncomingChatContext {
        user_id,
        sender_name,
        sender_username,
        chat_id,
        chat_type,
        trusted_chat: None,
        message_id,
        message_text,
        reply_to_message_id,
        reply_to_user_id,
        reply_to_sender_name,
        reply_to_message_text,
        operator_is_anonymous_admin,
        has_voice,
        is_reply_to_bot,
        is_mention,
        has_wake_word: has_wake,
        has_nickname_wake: has_nick,
        is_follow_up: false,
        trigger_kind: TriggerKind::None,
    };

    let kind = classify_trigger(&ctx, perf, None);
    ctx.trigger_kind = kind;
    ctx.is_follow_up = kind == TriggerKind::FollowUp;
    ctx
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmiobot_core::{ChatType, TriggerKind};

    fn perf() -> PerformanceConfig {
        PerformanceConfig::default()
    }

    #[test]
    fn explicit_mention_sets_trigger() {
        let ctx = build_incoming_context(
            1,
            Some("Alice".into()),
            Some("alice".into()),
            100,
            ChatType::Supergroup,
            1,
            "hi",
            None,
            None,
            None,
            None,
            false,
            false,
            false,
            true,
            &perf(),
        );
        assert_eq!(ctx.trigger_kind, TriggerKind::Explicit);
    }

    #[test]
    fn nickname_wake_in_context() {
        let mut perf = perf();
        perf.bot_nickname = "喵喵".into();
        let ctx = build_incoming_context(
            1,
            None,
            None,
            100,
            ChatType::Supergroup,
            1,
            "喵喵在吗",
            None,
            None,
            None,
            None,
            false,
            false,
            false,
            false,
            &perf,
        );
        assert!(ctx.has_nickname_wake);
        assert_eq!(ctx.trigger_kind, TriggerKind::Explicit);
    }

    #[test]
    fn preserves_reply_context_for_dispatch() {
        let ctx = build_incoming_context(
            1,
            Some("Alice".into()),
            Some("alice".into()),
            100,
            ChatType::Supergroup,
            2,
            "这句话什么意思？",
            Some(1),
            Some(9),
            Some("Alice".into()),
            Some("被引用的正文".into()),
            false,
            false,
            false,
            true,
            &perf(),
        );

        assert_eq!(ctx.reply_to_sender_name.as_deref(), Some("Alice"));
        assert_eq!(ctx.reply_to_message_text.as_deref(), Some("被引用的正文"));
        assert_eq!(ctx.sender_name.as_deref(), Some("Alice"));
        assert_eq!(ctx.sender_username.as_deref(), Some("alice"));
    }
}
