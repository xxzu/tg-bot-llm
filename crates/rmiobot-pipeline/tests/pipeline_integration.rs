use rmiobot_config::AppConfig;
use rmiobot_core::{ChatType, TriggerKind};
use rmiobot_pipeline::{build_incoming_context, ChatPipeline, FollowUpStore, MockLlmInvoker};
use std::sync::Arc;

fn test_config() -> AppConfig {
    AppConfig::load_example().expect("example config")
}

#[tokio::test]
async fn full_flow_spam_pre_gate_blocks_pipeline() {
    let cfg = test_config();
    let pipeline = ChatPipeline::new(&cfg, Arc::new(MockLlmInvoker::new("should not send")));

    let ctx = build_incoming_context(
        1,
        None,
        None,
        100,
        ChatType::Supergroup,
        1,
        "加微信刷单日赚",
        None,
        None,
        None,
        None,
        false,
        false,
        false,
        false,
        &cfg.performance,
    );

    let outcome = pipeline.process(ctx).await;
    assert!(outcome.handled);
    assert!(outcome.response_text.is_none());
}

#[tokio::test]
async fn full_flow_explicit_mention_to_mock_reply() {
    let cfg = test_config();
    let pipeline = ChatPipeline::new(&cfg, Arc::new(MockLlmInvoker::new("integration reply")));

    let ctx = build_incoming_context(
        1,
        None,
        None,
        100,
        ChatType::Supergroup,
        1,
        "hello bot",
        None,
        None,
        None,
        None,
        false,
        false,
        false,
        true,
        &cfg.performance,
    );

    assert_eq!(ctx.trigger_kind, TriggerKind::Explicit);

    let outcome = pipeline.process(ctx).await;
    assert!(outcome.handled);
    assert_eq!(outcome.response_text.as_deref(), Some("integration reply"));
}

#[tokio::test]
async fn full_flow_follow_up_after_bot_reply() {
    let cfg = test_config();
    let store = Arc::new(FollowUpStore::new());
    let now = FollowUpStore::now_unix();
    store.record_bot_reply_with_timestamp(300, 5, "first reply", 50, now);

    let pipeline = ChatPipeline::with_store(
        &cfg,
        Arc::new(MockLlmInvoker::new("second reply")),
        Arc::new(rmiobot_core::FailOpenJudge),
        store,
    );

    let ctx = build_incoming_context(
        5,
        None,
        None,
        300,
        ChatType::Supergroup,
        51,
        "接着问",
        None,
        None,
        None,
        None,
        false,
        false,
        false,
        false,
        &cfg.performance,
    );

    assert_eq!(ctx.trigger_kind, TriggerKind::None);

    let outcome = pipeline.process(ctx).await;
    assert!(outcome.handled);
    assert_eq!(outcome.trigger_kind, TriggerKind::FollowUp);
}

#[tokio::test]
async fn full_flow_ai_disabled_keyword_fallback() {
    let cfg = test_config();
    let pipeline = ChatPipeline::new(&cfg, Arc::new(MockLlmInvoker::new("should not use")));

    let ctx = build_incoming_context(
        1,
        None,
        None,
        100,
        ChatType::Supergroup,
        1,
        "你好",
        None,
        None,
        None,
        None,
        false,
        false,
        true,
        false,
        &cfg.performance,
    );

    let outcome = pipeline.process_with_ai_enabled(ctx, false).await;
    assert!(outcome.handled);
    let reply = outcome.response_text.expect("simple reply");
    assert!(!reply.is_empty());
}

#[tokio::test]
async fn full_flow_records_follow_up_only_after_delivery() {
    let cfg = test_config();
    let store = Arc::new(FollowUpStore::new());
    let pipeline = ChatPipeline::with_store(
        &cfg,
        Arc::new(MockLlmInvoker::new("a\n\nb\n\nc")),
        Arc::new(rmiobot_core::FailOpenJudge),
        store.clone(),
    );

    let ctx = build_incoming_context(
        1,
        None,
        None,
        400,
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
        &cfg.performance,
    );

    let outcome = pipeline.process(ctx).await;
    assert!(outcome.handled);
    assert_eq!(store.get_last_bot_reply_text(400), "");

    let reply = outcome.response_text.expect("pipeline reply");
    pipeline.record_delivered_reply(400, 1, &reply, 27, "hi");
    assert_eq!(store.get_last_bot_reply_text(400), "a\n\nb\n\nc");
    let recorded = store.get_chat_last_reply(400).expect("delivered reply");
    assert_eq!(recorded.message_id, 27);
    assert_eq!(recorded.original_user_message, "hi");
}
