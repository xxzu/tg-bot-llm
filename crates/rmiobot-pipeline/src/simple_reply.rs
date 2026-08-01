use rand::SeedableRng;

const GREETING_FALLBACK: &[&str] = &["喵~", "嗯？", "在呢~", "有事说~"];

static KEYWORD_REPLIES: &[(&str, &[&str])] = &[
    ("你好", &["喵~ 你好呀", "你好，有什么事吗？"]),
    ("hello", &["Hello~ 喵", "Hi there!"]),
    ("hi", &["Hi~ 喵"]),
    ("在吗", &["在的喵", "在呢，说吧~"]),
    ("在不在", &["在的喵~"]),
    ("谢谢", &["不客气喵~", "小事一桩~"]),
    ("感谢", &["不用谢喵"]),
    ("晚安", &["晚安喵~ 好梦", "晚安，早点休息~"]),
    ("早安", &["早安喵~", "早上好呀~"]),
    ("早上好", &["早安喵~"]),
    ("再见", &["拜拜喵~", "下次见~"]),
    ("拜拜", &["拜拜~"]),
    ("喵", &["喵喵~", "喵？"]),
    ("哈哈", &["嘿嘿~", "笑什么呀~"]),
    ("厉害", &["还行吧~", "过奖了喵"]),
    ("牛逼", &["还行还行~"]),
    ("666", &["6 什么 6~"]),
    (
        "help",
        &["试试 @我 或直接说问题喵~", "需要 AI 回复请开启群 AI 开关~"],
    ),
    ("帮助", &["@我 或回复我即可，AI 关闭时只能关键词闲聊喵~"]),
];

fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub fn match_simple_reply(text: &str) -> Option<String> {
    let mut rng = rand::rngs::StdRng::seed_from_u64(0);
    match_simple_reply_with_rng(text, &mut rng)
}

pub fn match_simple_reply_with_rng(text: &str, rng: &mut impl rand::Rng) -> Option<String> {
    let norm = normalize(text);
    if norm.is_empty() {
        let idx = rng.random_range(0..GREETING_FALLBACK.len());
        return Some(GREETING_FALLBACK[idx].to_string());
    }

    for (keyword, replies) in KEYWORD_REPLIES {
        if norm.contains(keyword) {
            let idx = rng.random_range(0..replies.len());
            return Some(replies[idx].to_string());
        }
    }

    if norm.len() <= 8 {
        let idx = rng.random_range(0..GREETING_FALLBACK.len());
        return Some(GREETING_FALLBACK[idx].to_string());
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::SeedableRng;

    #[test]
    fn simple_reply_keyword() {
        let mut rng = StdRng::seed_from_u64(0);
        assert!(match_simple_reply_with_rng("你好呀", &mut rng).is_some());
    }

    #[test]
    fn simple_reply_empty_greeting() {
        let mut rng = StdRng::seed_from_u64(0);
        assert!(match_simple_reply_with_rng("", &mut rng).is_some());
    }

    #[test]
    fn simple_reply_long_unmatched_returns_none() {
        let mut rng = StdRng::seed_from_u64(0);
        assert!(match_simple_reply_with_rng("这是一段完全无关的长文本内容", &mut rng).is_none());
    }

    #[test]
    fn simple_reply_goodnight() {
        let mut rng = StdRng::seed_from_u64(1);
        let reply = match_simple_reply_with_rng("晚安", &mut rng).expect("reply");
        assert!(reply.contains('喵') || reply.contains("晚安"));
    }
}
