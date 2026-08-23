use std::sync::Arc;

use rand::rngs::StdRng;
use rand::SeedableRng;
use rmiobot_config::{AppConfig, BayesSpamConfig, PerformanceConfig};
use rmiobot_core::{
    FollowUpJudge, FollowUpJudgeInput, IncomingChatContext, PipelineOutcome, ReplyDeliveryMode,
    TriggerKind,
};
use rmiobot_spam::{BayesSpamConfig as SpamRuntimeConfig, BayesSpamDetector};
use tokio::sync::mpsc;
use tracing::{debug, info};

use crate::dispatch::LlmInvoker;
use crate::follow_up::FollowUpStore;
use crate::pre_gate::{pre_gate, PreGateDeps, PreGateMessageOpts};
use crate::present::present_plan;
use crate::simple_reply::match_simple_reply_with_rng;
use crate::trigger::{classify_trigger, is_explicit_wake};

pub struct ChatPipeline {
    perf: PerformanceConfig,
    follow_up_enabled: bool,
    follow_up_llm_judge: bool,
    store: Arc<FollowUpStore>,
    invoker: Arc<dyn LlmInvoker>,
    judge: Arc<dyn FollowUpJudge>,
    pre_gate: PreGateDeps,
}

fn spam_runtime_config(cfg: &BayesSpamConfig) -> SpamRuntimeConfig {
    SpamRuntimeConfig {
        enabled: cfg.enabled,
        probability_threshold: cfg.probability_threshold,
        chinese_space_threshold: cfg.chinese_space_threshold,
        short_message_word_threshold: cfg.short_message_word_threshold,
    }
}

impl ChatPipeline {
    pub fn new(config: &AppConfig, invoker: Arc<dyn LlmInvoker>) -> Self {
        Self::with_judge(config, invoker, Arc::new(rmiobot_core::FailOpenJudge))
    }

    pub fn with_judge(
        config: &AppConfig,
        invoker: Arc<dyn LlmInvoker>,
        judge: Arc<dyn FollowUpJudge>,
    ) -> Self {
        let detector = BayesSpamDetector::with_seeds(spam_runtime_config(&config.bayes_spam));
        Self {
            perf: config.performance.clone(),
            follow_up_enabled: config.agent.follow_up_enabled,
            follow_up_llm_judge: config.performance.follow_up_llm_judge,
            store: Arc::new(FollowUpStore::new()),
            invoker,
            judge,
            pre_gate: Self::build_pre_gate_deps(config, Arc::new(detector)),
        }
    }

    fn build_pre_gate_deps(config: &AppConfig, detector: Arc<BayesSpamDetector>) -> PreGateDeps {
        PreGateDeps::with_detector(detector)
            .with_moderate_other_bots(config.bayes_spam.moderate_other_bot_messages)
    }

    pub fn with_bayes_detector(
        config: &AppConfig,
        invoker: Arc<dyn LlmInvoker>,
        judge: Arc<dyn FollowUpJudge>,
        detector: Arc<BayesSpamDetector>,
    ) -> Self {
        Self {
            perf: config.performance.clone(),
            follow_up_enabled: config.agent.follow_up_enabled,
            follow_up_llm_judge: config.performance.follow_up_llm_judge,
            store: Arc::new(FollowUpStore::new()),
            invoker,
            judge,
            pre_gate: Self::build_pre_gate_deps(config, detector),
        }
    }

    pub fn with_store(
        config: &AppConfig,
        invoker: Arc<dyn LlmInvoker>,
        judge: Arc<dyn FollowUpJudge>,
        store: Arc<FollowUpStore>,
    ) -> Self {
        let detector = BayesSpamDetector::with_seeds(spam_runtime_config(&config.bayes_spam));
        Self {
            perf: config.performance.clone(),
            follow_up_enabled: config.agent.follow_up_enabled,
            follow_up_llm_judge: config.performance.follow_up_llm_judge,
            store,
            invoker,
            judge,
            pre_gate: Self::build_pre_gate_deps(config, Arc::new(detector)),
        }
    }

    pub fn with_pre_gate(
        config: &AppConfig,
        invoker: Arc<dyn LlmInvoker>,
        judge: Arc<dyn FollowUpJudge>,
        store: Arc<FollowUpStore>,
        pre_gate: PreGateDeps,
    ) -> Self {
        Self {
            perf: config.performance.clone(),
            follow_up_enabled: config.agent.follow_up_enabled,
            follow_up_llm_judge: config.performance.follow_up_llm_judge,
            store,
            invoker,
            judge,
            pre_gate,
        }
    }

    pub fn follow_up_store(&self) -> Arc<FollowUpStore> {
        Arc::clone(&self.store)
    }

    pub fn record_delivered_reply(
        &self,
        chat_id: i64,
        user_id: i64,
        response_text: &str,
        message_id: i32,
        original_user_message: &str,
    ) {
        self.store.record_bot_reply(
            chat_id,
            user_id,
            response_text,
            message_id,
            original_user_message,
        );
    }

    pub fn pre_gate_deps(&self) -> &PreGateDeps {
        &self.pre_gate
    }

    /// 供 Telegram 适配层在真正调用模型前决定是否启动 typing keepalive。
    /// 使用同一个 FollowUpStore，避免仅靠显式 @/reply 漏掉续聊触发。
    pub fn current_trigger_kind(&self, ctx: &IncomingChatContext) -> TriggerKind {
        classify_trigger(ctx, &self.perf, Some(&self.store))
    }

    pub async fn process_with_group_flags(
        &self,
        ctx: IncomingChatContext,
        ai_enabled: bool,
        bayes_enabled: bool,
        bot_guard_enabled: bool,
        from_user_is_bot: bool,
    ) -> PipelineOutcome {
        self.process_with_group_flags_stream(
            ctx,
            ai_enabled,
            bayes_enabled,
            bot_guard_enabled,
            from_user_is_bot,
            None,
        )
        .await
    }

    pub async fn process_with_group_flags_stream(
        &self,
        mut ctx: IncomingChatContext,
        ai_enabled: bool,
        bayes_enabled: bool,
        bot_guard_enabled: bool,
        from_user_is_bot: bool,
        stream_tx: Option<mpsc::Sender<String>>,
    ) -> PipelineOutcome {
        let mut gate = self.pre_gate.clone();
        gate.chat_bayes_enabled = Some(bayes_enabled);
        gate.chat_bot_guard_enabled = Some(bot_guard_enabled);

        if pre_gate(&ctx, &gate, PreGateMessageOpts { from_user_is_bot }) {
            return PipelineOutcome {
                handled: true,
                response_text: None,
                trigger_kind: ctx.trigger_kind,
                delivery_mode: ReplyDeliveryMode::None,
            };
        }

        let kind = classify_trigger(&ctx, &self.perf, Some(&self.store));
        ctx.trigger_kind = kind;
        ctx.is_follow_up = kind == TriggerKind::FollowUp;

        if kind == TriggerKind::None {
            let reason = self.store.follow_up_rejection_reason(
                ctx.chat_id,
                ctx.user_id,
                ctx.message_id,
                &self.perf,
                FollowUpStore::now_unix(),
            );
            debug!(
                chat_id = ctx.chat_id,
                user_id = ctx.user_id,
                message_id = ctx.message_id,
                ?reason,
                "group message did not trigger pipeline"
            );
            return PipelineOutcome {
                handled: false,
                response_text: None,
                trigger_kind: kind,
                delivery_mode: ReplyDeliveryMode::None,
            };
        }

        if !ai_enabled {
            if is_explicit_wake(&ctx) {
                let mut rng = pipeline_rng(&ctx);
                let reply = match_simple_reply_with_rng(&ctx.message_text, &mut rng);
                return PipelineOutcome {
                    handled: true,
                    response_text: reply,
                    trigger_kind: kind,
                    delivery_mode: ReplyDeliveryMode::MultiSegment,
                };
            }
            return PipelineOutcome {
                handled: true,
                response_text: None,
                trigger_kind: kind,
                delivery_mode: ReplyDeliveryMode::None,
            };
        }

        debug!(chat_id = ctx.chat_id, ?kind, "pipeline trigger");
        self.process_triggered(ctx, kind, true, stream_tx).await
    }

    pub async fn process(&self, ctx: IncomingChatContext) -> PipelineOutcome {
        self.process_with_group_flags(ctx, true, true, true, false)
            .await
    }

    pub async fn process_with_ai_enabled(
        &self,
        ctx: IncomingChatContext,
        ai_enabled: bool,
    ) -> PipelineOutcome {
        self.process_with_group_flags(ctx, ai_enabled, true, true, false)
            .await
    }

    async fn process_triggered(
        &self,
        ctx: IncomingChatContext,
        kind: TriggerKind,
        apply_follow_up_marks: bool,
        stream_tx: Option<mpsc::Sender<String>>,
    ) -> PipelineOutcome {
        if apply_follow_up_marks && ctx.chat_type.is_group_like() && self.follow_up_enabled {
            match kind {
                TriggerKind::Explicit => {
                    self.store.mark_explicit_trigger(ctx.chat_id, ctx.user_id);
                }
                TriggerKind::FollowUp => {
                    self.store.mark_follow_up_turn(ctx.chat_id, ctx.user_id);

                    if self.follow_up_llm_judge && !ctx.message_text.is_empty() {
                        let last = self.store.get_last_bot_reply_text(ctx.chat_id);
                        if !last.is_empty() && !self.judge_follow_up(&ctx, &last).await {
                            return PipelineOutcome {
                                handled: false,
                                response_text: None,
                                trigger_kind: kind,
                                delivery_mode: ReplyDeliveryMode::None,
                            };
                        }
                    }
                }
                TriggerKind::None => {}
            }
        }

        let dispatch = self.invoker.invoke_stream(&ctx, stream_tx).await;
        let mut rng = pipeline_rng(&ctx);
        let _plan = present_plan(
            &ctx,
            &dispatch.response_text,
            dispatch.delivery_mode,
            &self.perf,
            &mut rng,
        );

        info!(
            chat_id = ctx.chat_id,
            user_id = ctx.user_id,
            ?kind,
            "pipeline handled"
        );

        PipelineOutcome {
            handled: true,
            response_text: Some(dispatch.response_text),
            trigger_kind: kind,
            delivery_mode: dispatch.delivery_mode,
        }
    }

    async fn judge_follow_up(&self, ctx: &IncomingChatContext, last_reply: &str) -> bool {
        let last = self.store.get_chat_last_reply(ctx.chat_id);
        let input = FollowUpJudgeInput {
            last_bot_output: truncate500(last_reply),
            original_user_message: truncate500(
                last.as_ref()
                    .map(|r| r.original_user_message.as_str())
                    .unwrap_or(""),
            ),
            new_user_message: truncate500(&ctx.message_text),
        };
        self.judge.evaluate(input).await.relevant
    }
}

fn pipeline_rng(ctx: &IncomingChatContext) -> StdRng {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    StdRng::seed_from_u64(t ^ ctx.chat_id as u64 ^ ctx.user_id as u64)
}

fn truncate500(s: &str) -> String {
    s.chars().take(500).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::MockLlmInvoker;
    use async_trait::async_trait;
    use rmiobot_core::{ChatType, JudgeSource, RelevanceVerdict};
    struct IrrelevantJudge;

    #[test]
    fn truncate500_is_unicode_safe() {
        let input = "你".repeat(600);
        let truncated = truncate500(&input);
        assert_eq!(truncated.chars().count(), 500);
        assert!(truncated.chars().all(|character| character == '你'));
    }

    #[async_trait]
    impl FollowUpJudge for IrrelevantJudge {
        async fn evaluate(&self, _input: FollowUpJudgeInput) -> RelevanceVerdict {
            RelevanceVerdict {
                relevant: false,
                reason: Some("unrelated".into()),
                source: JudgeSource::RemoteLlm,
            }
        }
    }

    fn sample_ctx(chat_id: i64, user_id: i64, message_id: i32, text: &str) -> IncomingChatContext {
        IncomingChatContext {
            user_id,
            sender_name: None,
            sender_username: None,
            chat_id,
            chat_type: ChatType::Supergroup,
            trusted_chat: None,
            message_id,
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

    fn test_config() -> AppConfig {
        AppConfig::load_example().expect("example config")
    }

    #[tokio::test]
    async fn spam_pre_gate_blocks_ai() {
        let cfg = test_config();
        let pipeline = ChatPipeline::new(&cfg, Arc::new(MockLlmInvoker::new("should not send")));
        let mut ctx = sample_ctx(100, 1, 1, "加微信刷单日赚");
        ctx.is_mention = true;

        let outcome = pipeline.process(ctx).await;
        assert!(outcome.handled);
        assert!(outcome.response_text.is_none());
    }

    #[tokio::test]
    async fn explicit_mention_dispatches() {
        let cfg = test_config();
        let pipeline = ChatPipeline::new(&cfg, Arc::new(MockLlmInvoker::new("ai reply")));
        let mut ctx = sample_ctx(100, 1, 1, "hi");
        ctx.is_mention = true;

        let outcome = pipeline.process(ctx).await;
        assert!(outcome.handled);
        assert_eq!(outcome.response_text.as_deref(), Some("ai reply"));
        assert_eq!(outcome.trigger_kind, TriggerKind::Explicit);
    }

    #[tokio::test]
    async fn none_trigger_not_handled() {
        let cfg = test_config();
        let pipeline = ChatPipeline::new(&cfg, Arc::new(MockLlmInvoker::new("x")));
        let ctx = sample_ctx(100, 1, 1, "random chat");

        let outcome = pipeline.process(ctx).await;
        assert!(!outcome.handled);
    }

    #[tokio::test]
    async fn ai_off_explicit_uses_simple_reply() {
        let cfg = test_config();
        let pipeline = ChatPipeline::new(&cfg, Arc::new(MockLlmInvoker::new("ai")));
        let mut ctx = sample_ctx(100, 1, 1, "你好呀");
        ctx.is_mention = true;

        let outcome = pipeline.process_with_ai_enabled(ctx, false).await;
        assert!(outcome.handled);
        assert!(outcome.response_text.is_some());
    }

    #[tokio::test]
    async fn ai_off_follow_up_no_simple_reply() {
        let cfg = test_config();
        let store = Arc::new(FollowUpStore::new());
        let now = FollowUpStore::now_unix();
        store.record_bot_reply_with_timestamp(100, 1, "prev", 10, now);

        let pipeline = ChatPipeline::with_store(
            &cfg,
            Arc::new(MockLlmInvoker::new("ai")),
            Arc::new(rmiobot_core::FailOpenJudge),
            store,
        );
        let ctx = sample_ctx(100, 1, 11, "续聊");

        let outcome = pipeline.process_with_ai_enabled(ctx, false).await;
        assert!(outcome.handled);
        assert!(outcome.response_text.is_none());
    }

    #[tokio::test]
    async fn follow_up_judge_irrelevant_blocks() {
        let cfg = test_config();
        let store = Arc::new(FollowUpStore::new());
        let now = FollowUpStore::now_unix();
        store.record_bot_reply_with_timestamp(100, 1, "bot answer", 10, now);

        let pipeline = ChatPipeline::with_store(
            &cfg,
            Arc::new(MockLlmInvoker::new("should not send")),
            Arc::new(IrrelevantJudge),
            store,
        );
        let ctx = sample_ctx(100, 1, 11, "完全无关的内容");

        let outcome = pipeline.process(ctx).await;
        assert!(!outcome.handled);
    }

    #[tokio::test]
    async fn follow_up_within_window_dispatches() {
        let cfg = test_config();
        let store = Arc::new(FollowUpStore::new());
        let now = FollowUpStore::now_unix();
        store.record_bot_reply_with_timestamp(200, 10, "bot said hi", 100, now);
        store.mark_explicit_trigger(200, 10);
        store.mark_follow_up_turn(200, 10);

        let pipeline = ChatPipeline::with_store(
            &cfg,
            Arc::new(MockLlmInvoker::new("follow up reply")),
            Arc::new(rmiobot_core::FailOpenJudge),
            store,
        );
        let ctx = sample_ctx(200, 10, 101, "继续聊");

        let outcome = pipeline.process(ctx).await;
        assert!(outcome.handled);
        assert_eq!(outcome.trigger_kind, TriggerKind::FollowUp);
    }
}
