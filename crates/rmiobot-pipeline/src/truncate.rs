//! 回复长度硬限制（照抄大肥鱼 `QQPersona.limited()`，`QQPersona.mjs:241-253`）。
//!
//! 纯函数、无 IO：只在「发送前」把模型输出压到可接受长度，不参与任何模型请求参数。
//! 与 prompt 无关 —— prompt 管「想说什么」，这里管「最多能发多长」。

/// 硬顶：对齐大肥鱼 `characterCeiling`，防止配置写错把整段长文原样发出去。
const REPLY_HARD_CEILING: usize = 2000;

fn is_sentence_end(ch: char) -> bool {
    matches!(ch, '。' | '！' | '？' | '；' | '…' | '!' | '?' | ';')
}

/// 行内连续空白压成一个空格、去掉行首行尾空白；3 个以上连续换行压成 2 个。
fn compact_whitespace(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let mut joined = String::with_capacity(normalized.len());
    for (index, line) in normalized.split('\n').enumerate() {
        if index > 0 {
            joined.push('\n');
        }
        let mut first = true;
        for word in line.split_whitespace() {
            if !first {
                joined.push(' ');
            }
            joined.push_str(word);
            first = false;
        }
    }

    let mut out = String::with_capacity(joined.len());
    let mut pending_newlines = 0usize;
    for ch in joined.chars() {
        if ch == '\n' {
            pending_newlines += 1;
            continue;
        }
        for _ in 0..pending_newlines.min(2) {
            out.push('\n');
        }
        pending_newlines = 0;
        out.push(ch);
    }
    out.trim().to_string()
}

/// 按大肥鱼 `limited()` 的语义压缩 + 截断。
///
/// 1. 压缩多余空白（行内多空格压成一个、行首行尾去掉）；
/// 2. 3 个以上连续换行压成 2 个；
/// 3. 超长时回退到最后一个句末标点（`。！？；…!?;`），且该位置必须 ≥ `limit / 3`，
///    避免切成极短的一段；
/// 4. 仍超长则硬切（预留 1 个字符给省略号）并补 `…`。
///
/// 结果字符数永远 `<= limit`（`limit == 0` 返回空串）。按 `char` 切而非
/// grapheme cluster：中文场景足够，极端 emoji 组合可能被切开，接受这个代价
/// （不为此新增依赖）。
pub fn limit_reply(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let clean = compact_whitespace(text);
    if clean.is_empty() {
        return clean;
    }
    let limit = limit.min(REPLY_HARD_CEILING);
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= limit {
        return clean;
    }

    // 预留 1 个字符给省略号，保证截断结果不超限。
    let head = &chars[..limit - 1];
    let min_position = limit / 3;
    if let Some(end) = head.iter().rposition(|ch| is_sentence_end(*ch)) {
        if end >= min_position {
            return head[..=end].iter().collect();
        }
    }

    let mut out: String = head.iter().collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_only_compacted() {
        let out = limit_reply("  今天   好热啊   ", 120);
        assert_eq!(out, "今天 好热啊");
    }

    #[test]
    fn text_at_limit_is_unchanged() {
        let text = "字".repeat(120);
        assert_eq!(limit_reply(&text, 120), text);
    }

    #[test]
    fn long_text_cuts_at_last_sentence_end() {
        let text = format!("{}。{}。尾巴", "一".repeat(60), "二".repeat(60));
        let out = limit_reply(&text, 120);
        assert!(out.chars().count() <= 120, "超限: {}", out.chars().count());
        assert!(out.ends_with('。'), "未在句末标点切: {out}");
        assert!(!out.ends_with('…'), "不该硬切: {out}");
    }

    #[test]
    fn no_punctuation_hard_cuts_with_ellipsis() {
        let text = "词".repeat(300);
        let out = limit_reply(&text, 120);
        assert_eq!(out.chars().count(), 120);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn early_punctuation_is_ignored() {
        // 句号出现在 limit/3 之前 → 不切，走硬切，避免切出极短一条。
        let text = format!("短句。{}", "长".repeat(300));
        let out = limit_reply(&text, 120);
        assert_eq!(out.chars().count(), 120);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn excessive_newlines_collapse_to_two() {
        let out = limit_reply("第一行\n\n\n\n\n第二行", 120);
        assert_eq!(out, "第一行\n\n第二行");
    }

    #[test]
    fn empty_and_zero_limit_are_safe() {
        assert_eq!(limit_reply("", 120), "");
        assert_eq!(limit_reply("   \n\n  ", 120), "");
        assert_eq!(limit_reply("有内容", 0), "");
        assert_eq!(limit_reply(&"超长".repeat(50), 1), "…");
    }
}
