//! 群消息随机表情回应。
//!
//! 设计：两层随机（要不要点 / 点哪个）+ 关键词黑名单 + 每群冷却。
//! 不分析消息语义（不调模型、不加延迟），只用字符串匹配躲开明显不适合的场景。
//! 任何失败都静默，绝不影响主流程。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use rmiobot_config::ReactionConfig;
use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId, ReactionType};

/// 明显不适合点表情的场景：直接跳过。纯字符串匹配，零成本。
const SKIP_KEYWORDS: &[&str] = &[
    "死", "去世", "走了", "过世", "病", "癌", "住院", "抢救", "手术", "ICU",
    "分手", "离婚", "失业", "裁员", "倒闭", "欠债", "还不上", "破产",
    "崩溃", "抑郁", "焦虑", "难受", "痛苦", "伤心", "哭", "emo",
    "求助", "救命", "报警", "自杀", "轻生", "不想活", "绝望",
    "吵架", "生气", "被骗", "出事", "事故", "危险", "火灾", "地震",
];

struct Cooldown {
    last: Mutex<HashMap<i64, Instant>>,
}

impl Cooldown {
    fn new() -> Self {
        Self {
            last: Mutex::new(HashMap::new()),
        }
    }

    /// 返回 true 表示可以点（同时刷新该群的时间戳）。
    fn allow(&self, chat_id: i64, cooldown_sec: u64) -> bool {
        let Ok(mut map) = self.last.lock() else {
            return false; // 锁中毒就当不允许，宁可少点
        };
        let now = Instant::now();
        if let Some(prev) = map.get(&chat_id) {
            if now.duration_since(*prev) < Duration::from_secs(cooldown_sec) {
                return false;
            }
        }
        map.insert(chat_id, now);
        true
    }
}

fn cooldown() -> &'static Cooldown {
    static C: OnceLock<Cooldown> = OnceLock::new();
    C.get_or_init(Cooldown::new)
}

/// 给一条群消息随机点个表情。失败静默。
pub async fn maybe_react(
    bot: &Bot,
    cfg: &ReactionConfig,
    chat_id: ChatId,
    msg_id: MessageId,
    text: &str,
) {
    if !cfg.enabled || cfg.emoji.is_empty() {
        return;
    }
    // 雷区过滤
    if SKIP_KEYWORDS.iter().any(|k| text.contains(k)) {
        return;
    }
    // 第一层随机：要不要点
    if (rand::random::<u32>() % 10_000) as f64 / 10_000.0 >= cfg.probability {
        return;
    }
    // 每群冷却
    if !cooldown().allow(chat_id.0, cfg.cooldown_sec) {
        return;
    }
    // 第二层随机：点哪个（索引法，不依赖 SliceRandom trait）
    let idx = (rand::random::<u32>() % cfg.emoji.len().max(1) as u32) as usize;
    let emoji = cfg.emoji[idx].clone();
    let _ = bot
        .set_message_reaction(chat_id, msg_id)
        .reaction(vec![ReactionType::Emoji { emoji }])
        .await;
}

/// 便捷入口：从 AppState 取配置，只对群聊生效，后台 fire-and-forget。
pub fn spawn_maybe_react(
    bot: Bot,
    cfg: std::sync::Arc<rmiobot_config::AppConfig>,
    msg: &teloxide::types::Message,
) {
    let chat = &msg.chat;
    if !(chat.is_group() || chat.is_supergroup()) {
        return;
    }
    let text = msg.text().or_else(|| msg.caption()).unwrap_or("").to_string();
    if text.is_empty() {
        return;
    }
    let reaction_cfg = cfg.reaction.clone();
    let chat_id = chat.id;
    let msg_id = msg.id;
    tokio::spawn(async move {
        maybe_react(&bot, &reaction_cfg, chat_id, msg_id, &text).await;
    });
}
