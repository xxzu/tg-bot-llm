use rand::Rng;
use rmiobot_config::PerformanceConfig;
use rmiobot_core::{IncomingChatContext, ReplyDeliveryMode};

use crate::follow_up::FollowUpStore;
use crate::output_policy::plan_text_delivery;

#[derive(Debug, Clone)]
pub struct PresentResult {
    pub segments: Vec<String>,
    pub delays: Vec<f64>,
    pub mode: &'static str,
}

pub fn present_plan(
    ctx: &IncomingChatContext,
    response_text: &str,
    delivery_mode: ReplyDeliveryMode,
    perf: &PerformanceConfig,
    rng: &mut impl Rng,
) -> PresentResult {
    let plan = plan_text_delivery(response_text, ctx.chat_type, delivery_mode, perf, rng);
    PresentResult {
        segments: plan.segments,
        delays: plan.delays,
        mode: plan.mode,
    }
}

pub fn record_present_side_effects(
    store: &FollowUpStore,
    ctx: &IncomingChatContext,
    response_text: &str,
    message_id: i32,
) {
    store.record_bot_reply(
        ctx.chat_id,
        ctx.user_id,
        response_text,
        message_id,
        &ctx.message_text,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::SeedableRng;
    use rmiobot_core::{ChatType, TriggerKind};

    fn sample_ctx() -> IncomingChatContext {
        IncomingChatContext {
            user_id: 1,
            sender_name: None,
            sender_username: None,
            chat_id: 100,
            chat_type: ChatType::Supergroup,
            trusted_chat: None,
            message_id: 5,
            message_text: "hi".into(),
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

    #[test]
    fn present_records_bot_reply() {
        let store = FollowUpStore::new();
        let ctx = sample_ctx();
        record_present_side_effects(&store, &ctx, "reply text", 42);
        assert_eq!(store.get_last_bot_reply_text(100), "reply text");
    }

    #[test]
    fn present_plan_produces_segments() {
        let mut rng = StdRng::seed_from_u64(7);
        let ctx = sample_ctx();
        let perf = PerformanceConfig::default();
        let result = present_plan(
            &ctx,
            "a\n\nb",
            ReplyDeliveryMode::MultiSegment,
            &perf,
            &mut rng,
        );
        assert_eq!(result.segments.len(), 2);
    }
}
