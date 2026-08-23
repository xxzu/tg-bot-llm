use rmiobot_core::IncomingChatContext;
use rmiobot_spam::{BayesSpamDetector, ClassificationResult};

/// pre_gate 依赖：贝叶斯检测器 + 群级开关（per-chat 配置待 storage 落地）。
#[derive(Clone)]
pub struct PreGateDeps {
    pub detector: std::sync::Arc<BayesSpamDetector>,
    /// 群级 bayes 开关；None 表示尚未加载群配置，默认开启。
    pub chat_bayes_enabled: Option<bool>,
    /// 群级 bot_guard 开关（与 group_settings.bot_guard_enabled 对齐）。
    pub chat_bot_guard_enabled: Option<bool>,
    /// 是否对其它机器人消息做 bayes 预审（全局 bayes_spam.moderate_other_bot_messages）。
    pub moderate_other_bot_messages: bool,
}

impl PreGateDeps {
    pub fn new(detector: BayesSpamDetector) -> Self {
        Self {
            detector: std::sync::Arc::new(detector),
            chat_bayes_enabled: None,
            chat_bot_guard_enabled: None,
            moderate_other_bot_messages: true,
        }
    }

    pub fn with_detector(detector: std::sync::Arc<BayesSpamDetector>) -> Self {
        Self {
            detector,
            chat_bayes_enabled: None,
            chat_bot_guard_enabled: None,
            moderate_other_bot_messages: true,
        }
    }

    pub fn with_moderate_other_bots(mut self, enabled: bool) -> Self {
        self.moderate_other_bot_messages = enabled;
        self
    }

    pub fn with_chat_bayes_enabled(mut self, enabled: bool) -> Self {
        self.chat_bayes_enabled = Some(enabled);
        self
    }

    pub fn with_chat_bot_guard_enabled(mut self, enabled: bool) -> Self {
        self.chat_bot_guard_enabled = Some(enabled);
        self
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PreGateMessageOpts {
    pub from_user_is_bot: bool,
}

/// 群聊违规预审；已处理（spam/忽略）返回 `true` 短路 pipeline。
pub fn pre_gate(ctx: &IncomingChatContext, deps: &PreGateDeps, opts: PreGateMessageOpts) -> bool {
    if !ctx.chat_type.is_group_like() {
        return false;
    }

    if opts.from_user_is_bot && !deps.moderate_other_bot_messages {
        return false;
    }

    if deps.chat_bayes_enabled == Some(false) {
        return false;
    }

    let _ = deps.chat_bot_guard_enabled;

    let result = deps
        .detector
        .classify_message(&ctx.message_text, ctx.chat_id, "");
    if result.is_spam {
        tracing::debug!(
            chat_id = ctx.chat_id,
            user_id = ctx.user_id,
            p_spam = result.p_spam,
            source = ?result.source,
            "pre_gate spam short-circuit"
        );
        return true;
    }
    false
}

pub fn classify_for_pre_gate(
    ctx: &IncomingChatContext,
    deps: &PreGateDeps,
) -> ClassificationResult {
    deps.detector
        .classify_message(&ctx.message_text, ctx.chat_id, "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmiobot_core::{ChatType, IncomingChatContext, TriggerKind};
    use rmiobot_spam::{BayesSpamConfig, BayesSpamDetector, ClassificationSource};

    fn sample_ctx(text: &str) -> IncomingChatContext {
        IncomingChatContext {
            user_id: 1,
            sender_name: None,
            sender_username: None,
            chat_id: 100,
            chat_type: ChatType::Supergroup,
            trusted_chat: None,
            message_id: 1,
            message_text: text.into(),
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

    fn seeded_deps() -> PreGateDeps {
        PreGateDeps::new(BayesSpamDetector::with_seeds(BayesSpamConfig::default()))
    }

    #[test]
    fn private_chat_never_short_circuits() {
        let mut ctx = sample_ctx("加微信");
        ctx.chat_type = ChatType::Private;
        assert!(!pre_gate(
            &ctx,
            &seeded_deps(),
            PreGateMessageOpts::default()
        ));
    }

    #[test]
    fn spam_message_short_circuits() {
        let ctx = sample_ctx("加微信刷单日赚");
        assert!(pre_gate(
            &ctx,
            &seeded_deps(),
            PreGateMessageOpts::default()
        ));
    }

    #[test]
    fn ham_message_continues_pipeline() {
        let ctx = sample_ctx("好的谢谢");
        assert!(!pre_gate(
            &ctx,
            &seeded_deps(),
            PreGateMessageOpts::default()
        ));
    }

    #[test]
    fn disabled_per_chat_skips_detection() {
        let ctx = sample_ctx("加微信刷单日赚");
        let deps = seeded_deps().with_chat_bayes_enabled(false);
        assert!(!pre_gate(&ctx, &deps, PreGateMessageOpts::default()));
    }

    #[test]
    fn other_bot_skipped_when_moderation_off() {
        let ctx = sample_ctx("加微信刷单日赚");
        let deps = seeded_deps().with_moderate_other_bots(false);
        assert!(!pre_gate(
            &ctx,
            &deps,
            PreGateMessageOpts {
                from_user_is_bot: true,
            }
        ));
    }

    #[test]
    fn disabled_global_detector_skips() {
        let ctx = sample_ctx("加微信刷单日赚");
        let deps = PreGateDeps::new(BayesSpamDetector::new(BayesSpamConfig {
            enabled: false,
            ..Default::default()
        }));
        assert!(!pre_gate(&ctx, &deps, PreGateMessageOpts::default()));
    }

    #[test]
    fn integration_spam_blocks_before_trigger() {
        let ctx = sample_ctx("加微信刷单日赚");
        let deps = seeded_deps();
        let blocked = pre_gate(&ctx, &deps, PreGateMessageOpts::default());
        assert!(blocked);
        let result = classify_for_pre_gate(&ctx, &deps);
        assert!(result.is_spam);
        assert_eq!(result.source, Some(ClassificationSource::Bayes));
    }
}
