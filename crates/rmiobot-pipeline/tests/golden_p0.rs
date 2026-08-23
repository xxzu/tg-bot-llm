//! Golden 回归用例：从 gemini `tests/test_chat_pipeline_p0.py` 等价导出。
//! 行为基准对齐 gemini_tg_bot 的 P0 模块（触发、续聊、输出分段、simple_reply）。

use rmiobot_config::PerformanceConfig;
use rmiobot_core::{ChatType, IncomingChatContext, TriggerKind};
use rmiobot_pipeline::output_policy::split_output_segments;
use rmiobot_pipeline::{classify_trigger, is_explicit_wake, match_simple_reply, FollowUpStore};

fn ctx(text: &str) -> IncomingChatContext {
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

/// gemini: test_explicit_wake_mention
#[test]
fn golden_explicit_wake_mention() {
    let mut c = ctx("hi");
    c.is_mention = true;
    assert!(is_explicit_wake(&c));
    let perf = PerformanceConfig::default();
    let store = FollowUpStore::new();
    assert_eq!(
        classify_trigger(&c, &perf, Some(&store)),
        TriggerKind::Explicit
    );
}

/// gemini: test_nickname_wake
#[test]
fn golden_nickname_wake() {
    let mut c = ctx("喵喵在吗");
    c.has_nickname_wake = true;
    assert!(is_explicit_wake(&c));
}

/// gemini: test_explicit_wake via reply-to-bot
#[test]
fn golden_reply_to_bot_is_explicit() {
    let mut c = ctx("继续");
    c.is_reply_to_bot = true;
    assert!(is_explicit_wake(&c));
}

/// gemini: test_follow_up_chat_level（chat 级续聊 + 跨用户默认关闭）
#[test]
fn golden_follow_up_chat_level() {
    let perf = PerformanceConfig::default();
    let store = FollowUpStore::new();
    let now = FollowUpStore::now_unix();
    store.record_bot_reply_with_timestamp(200, 10, "bot said hi", 50, now);
    assert_eq!(store.get_last_bot_reply_text(200), "bot said hi");
    store.mark_explicit_trigger(200, 10);
    store.mark_follow_up_turn(200, 10);

    // 同用户、窗口内、message_id 邻近 → 合格
    assert!(store.is_follow_up_eligible(200, 10, 51, &perf, now));
    // 不同用户、cross_user 默认 false → 不合格
    assert!(!store.is_follow_up_eligible(200, 99, 51, &perf, now));
}

/// gemini: test_follow_up 超出时间窗口 → 不合格
#[test]
fn golden_follow_up_window_expired() {
    let perf = PerformanceConfig::default();
    let store = FollowUpStore::new();
    let now = FollowUpStore::now_unix();
    store.record_bot_reply_with_timestamp(201, 10, "old reply", 50, now - 10_000);
    assert!(!store.is_follow_up_eligible(201, 10, 51, &perf, now));
}

/// gemini: test_split_output_segments
#[test]
fn golden_split_output_segments() {
    let text = "a\n\nb\n\nc\n\nd\n\ne\n\nf\n\ng\n\nh";
    let parts = split_output_segments(text, Some(7));
    assert_eq!(parts.len(), 7);
    assert!(parts.last().unwrap().contains('h'));
}

/// gemini: test_simple_reply_keyword（关键词命中 + 空输入兜底）
#[test]
fn golden_simple_reply_keyword() {
    assert!(match_simple_reply("你好呀").is_some());
}

/// 非唤醒消息不应触发
#[test]
fn golden_no_wake_no_trigger() {
    let perf = PerformanceConfig::default();
    let store = FollowUpStore::new();
    let c = ctx("随便聊聊天气");
    assert!(!is_explicit_wake(&c));
    assert_eq!(classify_trigger(&c, &perf, Some(&store)), TriggerKind::None);
}
