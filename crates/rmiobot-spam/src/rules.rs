//! 规则预检（对齐 gemini bayes_spam/rules.py）。

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleResult {
    pub is_spam: bool,
    pub reason: String,
}

impl RuleResult {
    pub fn ham() -> Self {
        Self {
            is_spam: false,
            reason: String::new(),
        }
    }
}

/// 汉字间故意加空格规避关键词（如「跟 单 像 捡 钱」）。
pub fn check_chinese_spacing_spam(
    text: &str,
    ratio_threshold: f64,
    min_chinese_chars: usize,
) -> RuleResult {
    let has_han = text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    if text.is_empty() || !has_han {
        return RuleResult::ham();
    }

    let chars: Vec<char> = text.chars().collect();
    let chinese = chars
        .iter()
        .filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c))
        .count();
    if chinese < min_chinese_chars {
        return RuleResult::ham();
    }

    let mut spaced = 0usize;
    for (i, c) in chars.iter().enumerate() {
        if ('\u{4e00}'..='\u{9fff}').contains(c)
            && i + 1 < chars.len()
            && chars[i + 1].is_whitespace()
        {
            spaced += 1;
        }
    }

    let ratio = spaced as f64 / chinese as f64;
    if ratio > ratio_threshold {
        RuleResult {
            is_spam: true,
            reason: format!("chinese_spacing_ratio={ratio:.2}"),
        }
    } else {
        RuleResult::ham()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_spaced_chinese_spam() {
        let r = check_chinese_spacing_spam("跟 单 像 捡 钱 一 起", 0.8, 5);
        assert!(r.is_spam);
    }

    #[test]
    fn normal_chinese_is_ham() {
        let r = check_chinese_spacing_spam("今天天气不错，大家聊聊", 0.8, 5);
        assert!(!r.is_spam);
    }
}
