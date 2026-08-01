//! 分词（对齐 gemini bayes_spam/tokenizer.py；中文无 jieba 时整段作为 token）。

use crate::cleaner::clean_text;

const PUNCT_CHARS: &str = r#"。、，！？；：""''（）【】《》…—–!?.,;:'"()[]{}"#;

fn is_emoji(c: char) -> bool {
    matches!(c,
        '\u{1F300}'..='\u{1FAFF}'
            | '\u{2600}'..='\u{27BF}'
    )
}

fn is_han_run(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

fn is_punct_only(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| PUNCT_CHARS.contains(c))
}

fn is_num_only(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    s.chars().all(|c| {
        c.is_ascii_digit()
            || matches!(
                c,
                '一' | '二'
                    | '三'
                    | '四'
                    | '五'
                    | '六'
                    | '七'
                    | '八'
                    | '九'
                    | '十'
                    | '百'
                    | '千'
                    | '万'
                    | '亿'
                    | '零'
            )
    })
}

fn tokenize_parts(cleaned: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut current_kind = 0u8; // 0=none, 1=han, 2=alnum, 3=emoji, 4=punct

    for c in cleaned.chars() {
        let kind = if is_emoji(c) {
            3u8
        } else if ('\u{4e00}'..='\u{9fff}').contains(&c) {
            1u8
        } else if c.is_ascii_alphanumeric() {
            2u8
        } else if PUNCT_CHARS.contains(c) {
            4u8
        } else if c.is_whitespace() {
            if !current.is_empty() {
                parts.push(current.clone());
                current.clear();
                current_kind = 0;
            }
            continue;
        } else {
            0u8
        };

        if kind == 0 {
            continue;
        }

        if current.is_empty() || kind == current_kind || (kind == 3 && current_kind == 3) {
            current.push(c);
            current_kind = kind;
        } else {
            parts.push(current.clone());
            current.clear();
            current.push(c);
            current_kind = kind;
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

/// 分词入口。
pub fn tokenize(text: &str) -> Vec<String> {
    let cleaned = clean_text(text);
    if cleaned.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for token in tokenize_parts(&cleaned) {
        if token.trim().is_empty() {
            continue;
        }
        if token.chars().all(is_emoji) {
            out.extend(token.chars().map(|c| c.to_string()));
            continue;
        }
        if is_han_run(&token) {
            // Rust 无 jieba：按字切分以提升与训练样本的词重叠（Python 有 jieba 时按词）
            out.extend(token.chars().map(|c| c.to_string()));
            continue;
        }
        if is_punct_only(&token) || is_num_only(&token) {
            continue;
        }
        out.push(token.to_lowercase());
    }
    out.into_iter().filter(|t| !t.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_mixed_content() {
        let tokens = tokenize("加微信 hello 123");
        assert!(tokens.contains(&"加".to_string()));
        assert!(tokens.contains(&"信".to_string()));
        assert!(tokens.contains(&"hello".to_string()));
    }

    #[test]
    fn skips_punctuation_only() {
        let tokens = tokenize("你好，世界");
        assert!(!tokens.iter().any(|t| t == "，"));
    }
}
