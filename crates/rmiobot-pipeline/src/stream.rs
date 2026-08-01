//! 流式回复分块与编辑节流（对标 gemini `utils/stream_reply.py`）。
//! 不依赖 Telegram API，便于单测。

const TELEGRAM_MAX_LEN: usize = 4096;

pub fn ensure_telegram_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.len() <= TELEGRAM_MAX_LEN {
        return trimmed.to_string();
    }
    trimmed.chars().take(TELEGRAM_MAX_LEN).collect()
}

/// 按行优先拆成 <=4096 的块；首块尽量接近 threshold（对标 `_split_for_stream`）。
pub fn split_for_stream(text: &str, threshold: usize) -> Vec<String> {
    let content = ensure_telegram_text(text);
    if content.is_empty() {
        return Vec::new();
    }
    if content.len() <= threshold {
        return vec![content];
    }

    let lines: Vec<&str> = content.split('\n').collect();
    let mut chunks: Vec<String> = Vec::new();
    let mut chunk = String::new();
    let mut first_limit = threshold;

    for line in lines {
        let limit = if chunks.is_empty() {
            first_limit
        } else {
            TELEGRAM_MAX_LEN
        };
        let candidate = if chunk.is_empty() {
            format!("{line}\n")
        } else {
            format!("{chunk}{line}\n")
        };
        if candidate.trim_end_matches('\n').len() > limit && !chunk.is_empty() {
            chunks.push(chunk.trim_end().to_string());
            chunk = format!("{line}\n");
            first_limit = TELEGRAM_MAX_LEN;
        } else {
            chunk = candidate;
        }
    }

    if chunk.trim().is_empty() {
        if chunks.is_empty() {
            vec![content.chars().take(TELEGRAM_MAX_LEN).collect()]
        } else {
            chunks
        }
    } else {
        chunks.push(chunk.trim_end().to_string());
        chunks
    }
}

/// 是否应触发占位消息编辑（节流）。
pub fn should_edit_stream(
    full_len: usize,
    last_edit_elapsed_sec: f64,
    edit_interval_sec: f64,
    is_first_edit: bool,
) -> bool {
    if full_len == 0 {
        return false;
    }
    if is_first_edit {
        return true;
    }
    last_edit_elapsed_sec >= edit_interval_sec
}

/// 流式预览文本（单条 edit 上限）。
pub fn stream_preview(full: &str, _split_threshold: usize) -> String {
    full.chars().take(TELEGRAM_MAX_LEN).collect()
}

/// 流式结束后是否需要分多条发送。
pub fn needs_finalize_split(full: &str, split_threshold: usize) -> bool {
    full.len() > split_threshold
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_short_text_single_chunk() {
        let chunks = split_for_stream("hello", 2000);
        assert_eq!(chunks, vec!["hello"]);
    }

    #[test]
    fn split_by_lines_respects_threshold() {
        let line = "x".repeat(500);
        let text = format!("{line}\n{line}\n{line}");
        let chunks = split_for_stream(&text, 600);
        assert!(chunks.len() >= 2);
        for c in &chunks {
            assert!(c.len() <= TELEGRAM_MAX_LEN);
        }
    }

    #[test]
    fn should_edit_first_time_always() {
        assert!(should_edit_stream(10, 0.0, 0.35, true));
    }

    #[test]
    fn should_edit_throttled() {
        assert!(!should_edit_stream(10, 0.1, 0.35, false));
        assert!(should_edit_stream(10, 0.4, 0.35, false));
    }

    #[test]
    fn needs_finalize_when_over_threshold() {
        assert!(needs_finalize_split(&"a".repeat(2500), 2000));
        assert!(!needs_finalize_split("short", 2000));
    }

    #[test]
    fn ensure_truncates_over_4096() {
        let big = "字".repeat(5000);
        assert_eq!(ensure_telegram_text(&big).chars().count(), TELEGRAM_MAX_LEN);
    }
}
