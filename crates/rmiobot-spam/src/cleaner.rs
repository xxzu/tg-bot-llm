//! 文本清洗（对齐 gemini_tg_bot bayes_spam/cleaner.py）。

fn is_han(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn is_alnum(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

fn is_word_char(c: char) -> bool {
    is_han(c) || is_alnum(c)
}

pub fn clean_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut cleaned = text.trim().to_string();

    // 去掉汉字/字母数字之间的标点
    loop {
        let chars: Vec<char> = cleaned.chars().collect();
        let mut out = String::new();
        let mut changed = false;
        let mut i = 0;
        while i < chars.len() {
            if i + 2 < chars.len()
                && is_word_char(chars[i])
                && !chars[i + 1].is_whitespace()
                && !is_word_char(chars[i + 1])
                && is_word_char(chars[i + 2])
            {
                out.push(chars[i]);
                out.push(chars[i + 2]);
                i += 3;
                changed = true;
            } else {
                out.push(chars[i]);
                i += 1;
            }
        }
        if !changed {
            break;
        }
        cleaned = out;
    }

    // 去掉汉字之间的空格（仅当存在空格时合并）
    loop {
        let chars: Vec<char> = cleaned.chars().collect();
        let mut out = String::new();
        let mut changed = false;
        let mut i = 0;
        while i < chars.len() {
            if is_han(chars[i]) {
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if j > i + 1 && j < chars.len() && is_han(chars[j]) {
                    out.push(chars[i]);
                    i = j;
                    changed = true;
                    continue;
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        if !changed {
            break;
        }
        cleaned = out;
    }

    // 中英文/数字交界处加空格
    let chars: Vec<char> = cleaned.chars().collect();
    let mut spaced = String::new();
    for (idx, &c) in chars.iter().enumerate() {
        if idx > 0 {
            let prev = chars[idx - 1];
            if (is_han(prev) && is_alnum(c)) || (is_alnum(prev) && is_han(c)) {
                spaced.push(' ');
            }
        }
        spaced.push(c);
    }

    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_punctuation_between_han() {
        assert_eq!(clean_text("加·微·信"), "加微信");
    }

    #[test]
    fn collapses_han_spaces() {
        assert_eq!(clean_text("跟 单 像 捡 钱"), "跟单像捡钱");
    }
}
