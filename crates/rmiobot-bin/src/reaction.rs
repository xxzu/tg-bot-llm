//! 群消息随机表情回应。
//!
//! 两层随机（要不要点 / 点哪个）+ 负面情绪过滤 + 每群冷却。
//! 负面过滤 = 公开情感词典（5210 词，fannix/Chinese-Sentiment-Lexicon）+ 人工关键场景词。
//! 不调模型、不加延迟；任何失败静默，绝不影响主流程。

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use rmiobot_config::ReactionConfig;
use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId, ReactionType};

/// 公开中文情感词典的负面词（每行一个）。
const NEGATIVE_LEXICON_RAW: &str = include_str!("../data/negative_lexicon.txt");

/// 人工补充：词典覆盖不到的严肃/求助场景（这些词一出现就不该点表情）。
const CRITICAL_KEYWORDS: &[&str] = &[
    "去世", "过世", "离世", "走了", "没了", "葬礼", "后事", "遗书",
    "生病", "住院", "手术", "抢救", "确诊", "复发", "化疗", "ICU",
    "分手", "离婚", "出轨", "家暴", "虐待", "遗弃",
    "裁员", "欠薪", "讨薪", "维权", "欠债", "还不上", "催收",
    "求助", "救命", "报警", "自杀", "轻生", "不想活", "想不开",
    "抑郁", "焦虑症", "失眠", "崩溃了", "难受死", "好痛苦",
    "出事", "事故", "车祸", "火灾", "地震", "受伤", "抢救无效",
    "被骗", "诈骗", "跑路", "吵架", "打架", "闹翻",
];

fn negative_words() -> &'static HashSet<&'static str> {
    static S: OnceLock<HashSet<&'static str>> = OnceLock::new();
    S.get_or_init(|| {
        NEGATIVE_LEXICON_RAW
            .lines()
            .map(str::trim)
            .filter(|w| !w.is_empty() && w.chars().count() >= 2)
            .collect()
    })
}

/// 消息是否命中负面/严肃场景（子串扫描，词表 5210 条，短消息开销可忽略）。
fn is_sensitive(text: &str) -> bool {
    if CRITICAL_KEYWORDS.iter().any(|k| text.contains(k)) {
        return true;
    }
    let chars: Vec<char> = text.chars().collect();
    let lex = negative_words();
    // 滑动窗口 2..=6 字，查词表
    for start in 0..chars.len() {
        for len in 2..=6 {
            if start + len > chars.len() {
                break;
            }
            let cand: String = chars[start..start + len].iter().collect();
            if lex.contains(cand.as_str()) {
                return true;
            }
        }
    }
    false
}

struct Cooldown {
    last: Mutex<HashMap<i64, Instant>>,
}

impl Cooldown {
    fn new() -> Self {
        Self {
            last: Mutex::new(HashMap::new()),
        }
    }

    fn allow(&self, chat_id: i64, cooldown_sec: u64) -> bool {
        let Ok(mut map) = self.last.lock() else {
            return false;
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
    // 第一层随机：要不要点（先做便宜的判断，省掉 88% 的词表扫描）
    if (rand::random::<u32>() % 10_000) as f64 / 10_000.0 >= cfg.probability {
        return;
    }
    // 负面/严肃场景直接跳过（5210 词词典 + 人工关键表）
    if is_sensitive(text) {
        return;
    }
    // 每群冷却
    if !cooldown().allow(chat_id.0, cfg.cooldown_sec) {
        return;
    }
    // 第二层随机：点哪个
    let idx = (rand::random::<u32>() % cfg.emoji.len().max(1) as u32) as usize;
    let emoji = cfg.emoji[idx].clone();
    let _ = bot
        .set_message_reaction(chat_id, msg_id)
        .reaction(vec![ReactionType::Emoji { emoji }])
        .await;
}

/// 便捷入口：只对群聊生效，后台 fire-and-forget。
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexicon_loaded() {
        assert!(negative_words().len() > 4000, "词表应加载 4000+ 词");
    }

    #[test]
    fn detects_critical_keywords() {
        assert!(is_sensitive("我爷爷昨天去世了"));
        assert!(is_sensitive("最近好焦虑，睡不着"));
        assert!(is_sensitive("公司裁员，我可能要失业"));
    }

    #[test]
    fn detects_lexicon_words() {
        assert!(is_sensitive("今天真是一塌糊涂"));
        assert!(is_sensitive("他这人一意孤行"));
    }

    #[test]
    fn normal_chat_passes() {
        assert!(!is_sensitive("今天天气不错啊"));
        assert!(!is_sensitive("list 和 tuple 啥区别"));
    }
}
