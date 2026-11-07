//! 主动搭话（proactive messaging）。
//!
//! 群里安静太久时，机器人像群友一样偶尔插一句话。整条链路刻意做成**旁路**：
//!
//! ```text
//! 定时器 → 夜间静默 → 群活跃度(idle) → 冷却 → 当日上限 → 掷骰子
//!        → 最近消息拼 prompt → 一次性补全(LlmRuntime::chat_once) → send_pipeline_reply
//! ```
//!
//! 安全护栏：
//! - 默认关闭；`enabled = false` 时 [`tick`] 在任何 I/O 之前返回，一次查询都不做。
//! - 只处理群聊（`chat_id < 0`），私聊永不主动。
//! - 夜间静默时段、每群冷却、每日上限、概率四道闸门。
//! - 任何失败只 `warn!`，不上抛、不 panic，不影响主流程。
//! - **不写 `conversation_messages`、不注册 follow-up、不进 `bot_conversations`**：
//!   主动消息对后续对话上下文零影响，因此不存在「自己接自己」的循环（详见文件末尾）。

use async_trait::async_trait;
use chrono::{Local, NaiveDateTime, Timelike, Utc};
use rmiobot_agent::LlmRuntime;
use rmiobot_config::{PerformanceConfig, ProactiveConfig};
use rmiobot_core::{ChatType, ReplyDeliveryMode};
use rmiobot_storage::{ChatActivity, ProactiveState, ProactiveStore};
use std::time::Duration;
use teloxide::prelude::*;
use tracing::{info, warn};

use crate::present::send_pipeline_reply;

/// 取多少条最近消息作为语境。
pub const CONTEXT_LINES: u32 = 8;
/// 单次生成的超时（秒）。
const GENERATE_TIMEOUT_SEC: u64 = 30;

/// 一次 tick 用的时钟快照。UTC 时间用于和数据库时间戳比较，
/// 本地小时/日期用于夜间静默与每日额度（显式传入，方便单测）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickClock {
    pub now_utc: NaiveDateTime,
    pub local_hour: u32,
    pub local_label: String,
    pub today: String,
}

impl TickClock {
    pub fn now() -> Self {
        let local = Local::now();
        Self {
            now_utc: Utc::now().naive_utc(),
            local_hour: local.hour(),
            local_label: local.format("%m月%d日 %H:%M").to_string(),
            today: local.format("%Y-%m-%d").to_string(),
        }
    }
}

/// 跳过的原因，便于日志与断言。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    Disabled,
    QuietHour,
    Idle,
    Cooldown,
    DailyCap,
    Dice,
    Empty,
    Error,
}

impl SkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::QuietHour => "quiet_hour",
            Self::Idle => "idle_not_reached",
            Self::Cooldown => "cooldown",
            Self::DailyCap => "daily_cap",
            Self::Dice => "dice",
            Self::Empty => "empty_reply",
            Self::Error => "error",
        }
    }
}

/// 一次 tick 的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickReport {
    pub disabled: bool,
    pub chats_examined: usize,
    pub sent: usize,
    pub skipped: Vec<SkipReason>,
}

/// 主动搭话需要的外部能力。真实实现见 [`RuntimeGateway`]；单测用内存实现。
#[async_trait]
pub trait ProactiveGateway: Send + Sync {
    async fn active_chats(&self, days: i64) -> Result<Vec<ChatActivity>, String>;
    async fn state(&self, chat_id: i64) -> Result<Option<ProactiveState>, String>;
    async fn context_lines(&self, chat_id: i64, limit: u32) -> Result<Vec<String>, String>;
    async fn compose(&self, chat_id: i64, prompt: &str) -> Result<String, String>;
    /// 返回 `true` 表示确实发出了一条消息。
    async fn deliver(&self, chat_id: i64, text: &str) -> Result<bool, String>;
    async fn record_sent(&self, chat_id: i64, today: &str) -> Result<(), String>;
}

/// 当日已开口次数：`today_date` 与今天不同则视为 0（跨天归零）。
pub fn effective_sent_today(state: Option<&ProactiveState>, today: &str) -> u32 {
    match state {
        Some(state) if state.today_date.as_deref() == Some(today) => {
            state.sent_today.max(0) as u32
        }
        _ => 0,
    }
}

/// 解析 `YYYY-MM-DD HH:MM:SS`（SQLite `datetime('now')`，UTC）。
pub fn parse_timestamp(value: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%d %H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%dT%H:%M:%S"))
        .ok()
}

/// `earlier` 距 `now` 多少分钟；未来时间按 0 处理。
pub fn minutes_since(earlier: NaiveDateTime, now: NaiveDateTime) -> i64 {
    (now - earlier).num_minutes().max(0)
}

/// 冷却判定：上次开口距今不足 `cooldown_minutes` 则仍然在冷却中。
pub fn in_cooldown(
    last_sent_at: Option<&str>,
    now: NaiveDateTime,
    cooldown_minutes: u32,
) -> bool {
    if cooldown_minutes == 0 {
        return false;
    }
    let Some(last) = last_sent_at.and_then(parse_timestamp) else {
        return false;
    };
    minutes_since(last, now) < i64::from(cooldown_minutes)
}

/// 把语境与当前时间拼成 prompt。刻意要求「可以不说」，让模型有机会放弃。
pub fn build_prompt(lines: &[String], clock: &TickClock) -> String {
    let context = if lines.is_empty() {
        "（群里最近没什么新消息）".to_string()
    } else {
        lines.join("\n")
    };
    format!(
        "你在群里潜水了一会儿。群里最近在聊这些：\n{context}\n\n\
         现在是 {time}。你不需要总结，也不用回答问题。\n\
         想插一句就插一句，像群友随手接话；不想说就只回一个 <SKIP>。\n\
         一句话，别超过 30 字。不要提\"刚才\"\"一直没说话\"这类元信息。",
        time = clock.local_label,
    )
}

/// 系统提示：只描述说话方式，不复用生产人格（避免两套 prompt 耦合）。
pub fn system_prompt(nickname: &str) -> String {
    let nickname = nickname.trim();
    let name = if nickname.is_empty() { "我" } else { nickname };
    format!(
        "你是群聊里的「{name}」，此刻在群里潜水。像普通群友一样随口说话：\
         只输出一句话，口语、自然、不超过 30 字；\
         不总结、不提问、不解释自己在做什么、不提自己是机器人、不客气寒暄。\
         实在没有想说的，就只输出 <SKIP>。"
    )
}

/// 清洗模型输出：去引号、压平换行、拒绝 `<SKIP>`、超长放弃。
pub fn parse_reply(raw: &str, max_chars: usize) -> Option<String> {
    let trimmed = raw.trim().trim_matches(|ch: char| {
        matches!(ch, '"' | '\'' | '“' | '”' | '‘' | '’' | '`' | '「' | '」')
    });
    let text = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    if text.to_uppercase().contains("SKIP") {
        return None;
    }
    if max_chars > 0 && text.chars().count() > max_chars {
        return None;
    }
    Some(text)
}

/// 跑一次检查。`enabled = false` 时立即返回，不触碰 gateway（零查询）。
pub async fn tick<G: ProactiveGateway + ?Sized>(
    cfg: &ProactiveConfig,
    clock: &TickClock,
    gateway: &G,
) -> TickReport {
    let mut report = TickReport::default();
    if !cfg.enabled {
        report.disabled = true;
        report.skipped.push(SkipReason::Disabled);
        return report;
    }
    if cfg.quiet_hours.contains(&clock.local_hour) {
        report.skipped.push(SkipReason::QuietHour);
        return report;
    }
    if cfg.probability <= 0.0 {
        report.skipped.push(SkipReason::Dice);
        return report;
    }

    let chats = match gateway.active_chats(cfg.active_days).await {
        Ok(chats) => chats,
        Err(error) => {
            warn!(%error, "主动搭话：查询活跃群失败，跳过本轮");
            report.skipped.push(SkipReason::Error);
            return report;
        }
    };

    for chat in chats {
        report.chats_examined += 1;
        let chat_id = chat.chat_id;
        let Some(last_message_at) = parse_timestamp(&chat.last_message_at) else {
            report.skipped.push(SkipReason::Error);
            continue;
        };
        if minutes_since(last_message_at, clock.now_utc) < i64::from(cfg.idle_minutes) {
            report.skipped.push(SkipReason::Idle);
            continue;
        }

        let state = match gateway.state(chat_id).await {
            Ok(state) => state,
            Err(error) => {
                warn!(%error, chat_id, "主动搭话：读取状态失败，跳过该群");
                report.skipped.push(SkipReason::Error);
                continue;
            }
        };

        if in_cooldown(
            state.as_ref().and_then(|state| state.last_sent_at.as_deref()),
            clock.now_utc,
            cfg.cooldown_minutes,
        ) {
            report.skipped.push(SkipReason::Cooldown);
            continue;
        }
        if effective_sent_today(state.as_ref(), &clock.today) >= cfg.max_per_day {
            report.skipped.push(SkipReason::DailyCap);
            continue;
        }

        if rand::random::<f64>() >= cfg.probability.clamp(0.0, 1.0) {
            report.skipped.push(SkipReason::Dice);
            continue;
        }

        let lines = match gateway.context_lines(chat_id, CONTEXT_LINES).await {
            Ok(lines) => lines,
            Err(error) => {
                warn!(%error, chat_id, "主动搭话：读取最近消息失败，跳过该群");
                report.skipped.push(SkipReason::Error);
                continue;
            }
        };
        let prompt = build_prompt(&lines, clock);
        let raw = match gateway.compose(chat_id, &prompt).await {
            Ok(raw) => raw,
            Err(error) => {
                warn!(%error, chat_id, "主动搭话：生成失败，跳过该群");
                report.skipped.push(SkipReason::Error);
                continue;
            }
        };
        let Some(text) = parse_reply(&raw, cfg.max_chars) else {
            report.skipped.push(SkipReason::Empty);
            continue;
        };

        match gateway.deliver(chat_id, &text).await {
            Ok(true) => {}
            Ok(false) => {
                report.skipped.push(SkipReason::Empty);
                continue;
            }
            Err(error) => {
                warn!(%error, chat_id, "主动搭话：发送失败，跳过该群");
                report.skipped.push(SkipReason::Error);
                continue;
            }
        }

        if let Err(error) = gateway.record_sent(chat_id, &clock.today).await {
            // 已经发出去了，状态没记上只会导致下次可能提前再开口，记日志即可。
            warn!(%error, chat_id, "主动搭话：写入状态失败");
        }
        report.sent += 1;
        info!(chat_id, text = %text, "主动搭话：已开口");
    }

    report
}

/// 真实实现：Postgres 走 SQLite store，聊天走 `LlmRuntime::chat_once`，发送走正常呈现管线。
pub struct RuntimeGateway {
    bot: Bot,
    llm: LlmRuntime,
    store: ProactiveStore,
    perf: PerformanceConfig,
    max_reply_chars: usize,
    nickname: String,
    streaming: bool,
}

impl RuntimeGateway {
    pub fn new(
        bot: Bot,
        llm: LlmRuntime,
        store: ProactiveStore,
        perf: PerformanceConfig,
        max_reply_chars: usize,
        streaming: bool,
    ) -> Self {
        let nickname = perf.bot_nickname.clone();
        Self {
            bot,
            llm,
            store,
            perf,
            max_reply_chars,
            nickname,
            streaming,
        }
    }
}

#[async_trait]
impl ProactiveGateway for RuntimeGateway {
    async fn active_chats(&self, days: i64) -> Result<Vec<ChatActivity>, String> {
        self.store.active_chats(days).await.map_err(|e| e.to_string())
    }

    async fn state(&self, chat_id: i64) -> Result<Option<ProactiveState>, String> {
        self.store.state(chat_id).await.map_err(|e| e.to_string())
    }

    async fn context_lines(&self, chat_id: i64, limit: u32) -> Result<Vec<String>, String> {
        self.store
            .recent_lines(chat_id, limit)
            .await
            .map_err(|e| e.to_string())
    }

    async fn compose(&self, chat_id: i64, prompt: &str) -> Result<String, String> {
        self.llm
            .chat_once(
                chat_id,
                &system_prompt(&self.nickname),
                prompt,
                GENERATE_TIMEOUT_SEC,
            )
            .await
    }

    async fn deliver(&self, chat_id: i64, text: &str) -> Result<bool, String> {
        let mode = if self.streaming {
            ReplyDeliveryMode::Stream
        } else {
            ReplyDeliveryMode::MultiSegment
        };
        let receipt = send_pipeline_reply(
            &self.bot,
            ChatId(chat_id),
            None,
            text,
            ChatType::Supergroup,
            mode,
            self.max_reply_chars,
            &self.perf,
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(receipt.sent)
    }

    async fn record_sent(&self, chat_id: i64, today: &str) -> Result<(), String> {
        self.store
            .record_sent(chat_id, today)
            .await
            .map_err(|e| e.to_string())
    }
}

/// 启动后台循环。`enabled = false` 时每轮只是 sleep，不做任何 I/O。
pub fn spawn_loop(gateway: RuntimeGateway, cfg: ProactiveConfig) {
    tokio::spawn(async move {
        let minutes = cfg.check_interval_minutes.clamp(1, 24 * 60);
        let interval = Duration::from_secs(u64::from(minutes) * 60);
        if !cfg.enabled {
            info!("主动搭话未启用（proactive.enabled=false），后台仅做空转");
        }
        loop {
            if cfg.enabled {
                let report = tick(&cfg, &TickClock::now(), &gateway).await;
                if report.sent > 0 || report.chats_examined > 0 {
                    let skipped = report
                        .skipped
                        .iter()
                        .map(|reason| reason.as_str())
                        .collect::<Vec<_>>()
                        .join(",");
                    info!(
                        chats = report.chats_examined,
                        sent = report.sent,
                        skipped = %skipped,
                        "主动搭话：本轮检查完成"
                    );
                }
            }
            tokio::time::sleep(interval).await;
        }
    });
}

// ---------------------------------------------------------------------------
// 为什么不会「自己接自己的话」
//
// 1. 生成走 `LlmRuntime::chat_once`：单次请求，`history` 为空，不读 `conversation_messages`。
// 2. 发送只调 `present::send_pipeline_reply`，它只负责渲染/打字/分条，不写任何会话状态，
//    也不会调用 `FollowUpStore::record_*` 打开续聊窗口。
// 3. 这里不调用 `pipeline.process_*`，因此不经过 `bot_conversations.try_admit`，
//    也不会产生 `assistant` 轮次；`handlers::message` 的写库逻辑完全没被触发。
// 4. 机器人在 Telegram 侧收不到自己发出的消息（Bot API 不回送自己的 update），
//    所以主动消息不会变成一条新的入站消息再去触发回复。
// 5. 结果就是：这条消息对后续上下文零影响。代价是机器人不会「记得」自己刚说过什么，
//    换来的是绝对不会形成 A→B→A 的自激循环。
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct MockGateway {
        chats: Vec<ChatActivity>,
        states: HashMap<i64, ProactiveState>,
        lines: Vec<String>,
        reply: String,
        deliver_ok: bool,
        calls: Mutex<Vec<String>>,
        sent: Mutex<Vec<(i64, String)>>,
        recorded: Mutex<Vec<(i64, String)>>,
    }

    impl MockGateway {
        fn new(last_message_at: &str) -> Self {
            Self {
                chats: vec![ChatActivity {
                    chat_id: -100,
                    last_message_at: last_message_at.to_string(),
                }],
                states: HashMap::new(),
                lines: vec!["alice: 今天好热".to_string(), "bob: 空调坏了".to_string()],
                reply: "我这边也热到化了".to_string(),
                deliver_ok: true,
                calls: Mutex::new(Vec::new()),
                sent: Mutex::new(Vec::new()),
                recorded: Mutex::new(Vec::new()),
            }
        }

        fn log(&self, call: &str) {
            if let Ok(mut calls) = self.calls.lock() {
                calls.push(call.to_string());
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }
    }

    #[async_trait]
    impl ProactiveGateway for MockGateway {
        async fn active_chats(&self, _days: i64) -> Result<Vec<ChatActivity>, String> {
            self.log("active_chats");
            Ok(self.chats.clone())
        }

        async fn state(&self, chat_id: i64) -> Result<Option<ProactiveState>, String> {
            self.log("state");
            Ok(self.states.get(&chat_id).cloned())
        }

        async fn context_lines(&self, _chat_id: i64, _limit: u32) -> Result<Vec<String>, String> {
            self.log("context_lines");
            Ok(self.lines.clone())
        }

        async fn compose(&self, _chat_id: i64, _prompt: &str) -> Result<String, String> {
            self.log("compose");
            Ok(self.reply.clone())
        }

        async fn deliver(&self, chat_id: i64, text: &str) -> Result<bool, String> {
            self.log("deliver");
            if let Ok(mut sent) = self.sent.lock() {
                sent.push((chat_id, text.to_string()));
            }
            Ok(self.deliver_ok)
        }

        async fn record_sent(&self, chat_id: i64, today: &str) -> Result<(), String> {
            self.log("record_sent");
            if let Ok(mut recorded) = self.recorded.lock() {
                recorded.push((chat_id, today.to_string()));
            }
            Ok(())
        }
    }

    fn clock(hour: u32) -> TickClock {
        TickClock {
            now_utc: NaiveDateTime::parse_from_str("2026-11-07 12:00:00", "%Y-%m-%d %H:%M:%S")
                .expect("clock"),
            local_hour: hour,
            local_label: "11月07日 20:00".to_string(),
            today: "2026-11-07".to_string(),
        }
    }

    fn config() -> ProactiveConfig {
        ProactiveConfig {
            enabled: true,
            probability: 1.0,
            ..ProactiveConfig::default()
        }
    }

    /// 群安静 200 分钟（> 默认 180）
    const IDLE: &str = "2026-11-07 08:40:00";

    #[tokio::test]
    async fn disabled_config_never_touches_storage() {
        let cfg = ProactiveConfig::default();
        assert!(!cfg.enabled);
        let gateway = MockGateway::new(IDLE);
        let report = tick(&cfg, &clock(12), &gateway).await;
        assert!(report.disabled);
        assert_eq!(report.sent, 0);
        assert!(gateway.calls().is_empty(), "enabled=false 必须零查询");
    }

    #[tokio::test]
    async fn quiet_hour_blocks_before_any_query() {
        let gateway = MockGateway::new(IDLE);
        // 默认 quiet_hours = 0..=7
        let report = tick(&config(), &clock(3), &gateway).await;
        assert_eq!(report.skipped, vec![SkipReason::QuietHour]);
        assert_eq!(report.sent, 0);
        assert!(gateway.calls().is_empty());
    }

    #[tokio::test]
    async fn recently_active_group_is_skipped() {
        let gateway = MockGateway::new("2026-11-07 11:50:00"); // 10 分钟前
        let report = tick(&config(), &clock(12), &gateway).await;
        assert_eq!(report.chats_examined, 1);
        assert_eq!(report.skipped, vec![SkipReason::Idle]);
        assert_eq!(report.sent, 0);
        assert!(!gateway.calls().contains(&"compose".to_string()));
    }

    #[tokio::test]
    async fn cooldown_and_daily_cap_both_block() {
        let mut cooling = MockGateway::new(IDLE);
        cooling.states.insert(
            -100,
            ProactiveState {
                chat_id: -100,
                last_sent_at: Some("2026-11-07 11:00:00".to_string()), // 60 分钟前 < 240
                sent_today: 0,
                today_date: Some("2026-11-07".to_string()),
            },
        );
        let report = tick(&config(), &clock(12), &cooling).await;
        assert_eq!(report.skipped, vec![SkipReason::Cooldown]);
        assert_eq!(report.sent, 0);
        assert!(!cooling.calls().contains(&"deliver".to_string()));

        let mut capped = MockGateway::new(IDLE);
        capped.states.insert(
            -100,
            ProactiveState {
                chat_id: -100,
                last_sent_at: Some("2026-11-06 12:00:00".to_string()), // 早已过冷却
                sent_today: 2,
                today_date: Some("2026-11-07".to_string()), // 今天已 2 次 = 上限
            },
        );
        let report = tick(&config(), &clock(12), &capped).await;
        assert_eq!(report.skipped, vec![SkipReason::DailyCap]);
        assert_eq!(report.sent, 0);
        assert!(!capped.calls().contains(&"deliver".to_string()));
    }

    #[tokio::test]
    async fn yesterday_quota_does_not_count_today() {
        let mut gateway = MockGateway::new(IDLE);
        gateway.states.insert(
            -100,
            ProactiveState {
                chat_id: -100,
                last_sent_at: Some("2026-11-06 12:00:00".to_string()),
                sent_today: 9,
                today_date: Some("2026-11-06".to_string()),
            },
        );
        let report = tick(&config(), &clock(12), &gateway).await;
        assert_eq!(report.sent, 1, "跨天后额度必须归零");
        assert_eq!(gateway.recorded.lock().map(|r| r.len()).unwrap_or(0), 1);
    }

    #[tokio::test]
    async fn sends_and_records_when_all_gates_pass() {
        let gateway = MockGateway::new(IDLE);
        let report = tick(&config(), &clock(12), &gateway).await;
        assert_eq!(report.sent, 1);
        assert_eq!(report.skipped, Vec::new());
        let sent = gateway.sent.lock().expect("sent");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, -100);
        assert_eq!(sent[0].1, "我这边也热到化了");
        let recorded = gateway.recorded.lock().expect("recorded");
        assert_eq!(recorded[0], (-100, "2026-11-07".to_string()));
    }

    #[tokio::test]
    async fn skip_token_and_overlong_reply_are_not_sent() {
        let mut skipper = MockGateway::new(IDLE);
        skipper.reply = "  <SKIP> ".to_string();
        let report = tick(&config(), &clock(12), &skipper).await;
        assert_eq!(report.skipped, vec![SkipReason::Empty]);
        assert_eq!(report.sent, 0);
        assert!(!skipper.calls().contains(&"deliver".to_string()));
        assert!(skipper.calls().contains(&"compose".to_string()));

        let mut long = MockGateway::new(IDLE);
        long.reply = "这句话非常非常长".repeat(20);
        let report = tick(&config(), &clock(12), &long).await;
        assert_eq!(report.sent, 0);
        assert_eq!(report.skipped, vec![SkipReason::Empty]);
    }

    #[test]
    fn prompt_and_reply_helpers_keep_the_contract() {
        let cfg = ProactiveConfig::default();
        assert_eq!(cfg.quiet_hours, (0..=7).collect::<Vec<u32>>());
        assert_eq!(cfg.idle_minutes, 180);
        assert_eq!(cfg.check_interval_minutes, 10);

        let prompt = build_prompt(&["alice: 今天好热".to_string()], &clock(12));
        assert!(prompt.contains("alice: 今天好热"));
        assert!(prompt.contains("11月07日 20:00"));
        assert!(prompt.contains("<SKIP>"));
        assert!(!prompt.contains("总结一下"));

        assert_eq!(parse_reply("“天太热了”", 60).as_deref(), Some("天太热了"));
        assert_eq!(parse_reply("skipped", 60), None);
        assert_eq!(parse_reply("", 60), None);
        assert!(parse_timestamp("2026-11-07 12:00:00").is_some());
        assert!(parse_timestamp("not-a-time").is_none());
        assert!(in_cooldown(Some("2026-11-07 11:30:00"), clock(12).now_utc, 240));
        assert!(!in_cooldown(Some("2026-11-07 08:00:00"), clock(12).now_utc, 240));
        assert!(!in_cooldown(None, clock(12).now_utc, 240));
    }
}
