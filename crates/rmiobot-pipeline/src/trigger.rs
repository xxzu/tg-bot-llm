use rmiobot_config::PerformanceConfig;
use rmiobot_core::{IncomingChatContext, TriggerKind};

use crate::follow_up::FollowUpStore;

const WAKE_WORDS: &[&str] = &["喵", "喵喵", "晚安"];

pub fn has_wake_word(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    WAKE_WORDS.iter().any(|w| text.contains(w))
}

pub fn has_nickname_wake(text: &str, nickname: &str) -> bool {
    let nick = nickname.trim();
    if nick.is_empty() || text.is_empty() {
        return false;
    }
    text.to_lowercase().contains(&nick.to_lowercase())
}

pub fn is_explicit_wake(ctx: &IncomingChatContext) -> bool {
    if !ctx.chat_type.is_group_like() {
        return true;
    }
    if ctx.is_reply_to_bot {
        return true;
    }
    if ctx.is_mention && (!ctx.message_text.is_empty() || ctx.has_voice) {
        return true;
    }
    if ctx.has_wake_word {
        return true;
    }
    if ctx.has_nickname_wake {
        return true;
    }
    false
}

pub fn classify_trigger(
    ctx: &IncomingChatContext,
    perf: &PerformanceConfig,
    store: Option<&FollowUpStore>,
) -> TriggerKind {
    if !ctx.chat_type.is_group_like() {
        if !ctx.message_text.is_empty() || ctx.has_voice {
            return TriggerKind::Explicit;
        }
        return TriggerKind::None;
    }

    if is_explicit_wake(ctx) {
        return TriggerKind::Explicit;
    }

    if ctx.is_follow_up {
        return TriggerKind::FollowUp;
    }

    if let Some(store) = store {
        let now = crate::follow_up::FollowUpStore::now_unix();
        if store.is_follow_up_eligible(ctx.chat_id, ctx.user_id, ctx.message_id, perf, now) {
            return TriggerKind::FollowUp;
        }
    }

    TriggerKind::None
}

pub fn evaluate_group_trigger(
    ctx: &IncomingChatContext,
    perf: &PerformanceConfig,
    store: Option<&FollowUpStore>,
) -> bool {
    classify_trigger(ctx, perf, store) != TriggerKind::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmiobot_core::{ChatType, IncomingChatContext, TriggerKind};

    fn sample_ctx() -> IncomingChatContext {
        IncomingChatContext {
            user_id: 1,
            sender_name: None,
            sender_username: None,
            chat_id: 100,
            chat_type: ChatType::Supergroup,
            trusted_chat: None,
            message_id: 1,
            message_text: "hello".into(),
            reply_to_message_id: None,
            reply_to_user_id: None,
            reply_to_sender_name: None,
            reply_to_message_text: None,
            operator_is_anonymous_admin: false,
            has_voice: false,
            is_reply_to_bot: false,
            is_mention: false,
            has_wake_word: false,
            has_nickname_wake: false,
            is_follow_up: false,
            trigger_kind: TriggerKind::None,
        }
    }

    fn perf() -> PerformanceConfig {
        PerformanceConfig::default()
    }

    #[test]
    fn explicit_wake_mention() {
        let mut c = sample_ctx();
        c.is_mention = true;
        assert!(is_explicit_wake(&c));
        assert_eq!(classify_trigger(&c, &perf(), None), TriggerKind::Explicit);
    }

    #[test]
    fn nickname_wake() {
        let mut c = sample_ctx();
        c.message_text = "喵喵在吗".into();
        c.has_nickname_wake = true;
        assert!(is_explicit_wake(&c));
    }

    #[test]
    fn reply_to_bot_is_explicit() {
        let mut c = sample_ctx();
        c.is_reply_to_bot = true;
        assert!(is_explicit_wake(&c));
    }

    #[test]
    fn wake_word_triggers_explicit() {
        let mut c = sample_ctx();
        c.has_wake_word = true;
        assert!(is_explicit_wake(&c));
    }

    #[test]
    fn private_chat_with_text_is_explicit() {
        let mut c = sample_ctx();
        c.chat_type = ChatType::Private;
        assert_eq!(classify_trigger(&c, &perf(), None), TriggerKind::Explicit);
    }

    #[test]
    fn group_no_signal_is_none() {
        let c = sample_ctx();
        assert_eq!(classify_trigger(&c, &perf(), None), TriggerKind::None);
    }

    #[test]
    fn follow_up_via_store() {
        let store = FollowUpStore::new();
        let now = FollowUpStore::now_unix();
        store.record_bot_reply_with_timestamp(100, 1, "bot hi", 10, now);

        let mut c = sample_ctx();
        c.message_id = 11;
        assert_eq!(
            classify_trigger(&c, &perf(), Some(&store)),
            TriggerKind::FollowUp
        );
    }
}
