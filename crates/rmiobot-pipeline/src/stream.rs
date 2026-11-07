//! 流式回复分块与编辑节流（对标 gemini `utils/stream_reply.py`）。
//! 不依赖 Telegram API，便于单测。

const TELEGRAM_MAX_LEN: usize = 4096;
/// 一条回复最多拆成几条消息（对标大肥鱼 QQ 机器人：10 条）。
const MAX_CHUNKS: usize = 10;

pub fn ensure_telegram_text(text: &str) -> String {
    text.trim().to_string()
}

/// 按行优先拆成 <=4096 的块；首块尽量接近 threshold（对标 `_split_for_stream`）。
pub fn split_for_stream(text: &str, threshold: usize) -> Vec<String> {
    let content = ensure_telegram_text(text);
    if content.is_empty() {
        return Vec::new();
    }
    let total_chars = content.chars().count();
    if total_chars <= threshold.min(TELEGRAM_MAX_LEN) {
        return vec![content];
    }

    // 对标大肥鱼：一条回复最多拆 10 条消息。
    // 内容超长时按条数放大每块大小，避免刷屏。
    let threshold = threshold.clamp(1, TELEGRAM_MAX_LEN);
    let chunks_needed = total_chars.div_ceil(threshold);
    let effective = if chunks_needed > MAX_CHUNKS {
        (total_chars / MAX_CHUNKS) + 1
    } else {
        threshold
    }
    .clamp(1, TELEGRAM_MAX_LEN);

    let chars: Vec<char> = content.chars().collect();
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let limit = if chunks.is_empty() {
            effective
        } else {
            TELEGRAM_MAX_LEN
        };
        let hard_end = (start + limit).min(chars.len());
        let end = if hard_end == chars.len() {
            hard_end
        } else {
            let window = &chars[start..hard_end];
            // 句末标点优先（多气泡更像人在打字），但要切过窗口一半才接受，
            // 否则会碎成很短的一条；退化顺序：句末标点 → 换行 → 硬切。
            let min_break = start + limit / 2;
            window
                .iter()
                .rposition(|ch| matches!(ch, '。' | '！' | '？' | '；' | '…' | '!' | '?' | ';'))
                .map(|offset| start + offset + 1)
                .filter(|pos| *pos >= min_break)
                .or_else(|| {
                    window
                        .iter()
                        .rposition(|ch| *ch == '\n')
                        .filter(|offset| *offset > 0)
                        .map(|offset| start + offset)
                })
                .unwrap_or(hard_end)
        };
        let chunk: String = chars[start..end].iter().collect();
        if !chunk.trim().is_empty() {
            chunks.push(chunk.trim().to_string());
        }
        start = end;
        while start < chars.len() && chars[start] == '\n' {
            start += 1;
        }
    }
    // 兜底：硬切场景下仍可能超过 MAX_CHUNKS，把多余的并进最后一条。
    if chunks.len() > MAX_CHUNKS {
        let tail: Vec<String> = chunks.split_off(MAX_CHUNKS - 1);
        chunks.push(tail.join(""));
    }

    chunks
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
    full.chars().count() > split_threshold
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
    fn ensure_preserves_long_output_for_splitting() {
        let big = "字".repeat(5000);
        assert_eq!(ensure_telegram_text(&big).chars().count(), 5000);
        let chunks = split_for_stream(&big, 2000);
        assert_eq!(
            chunks
                .iter()
                .map(|chunk| chunk.chars().count())
                .sum::<usize>(),
            5000
        );
        assert!(chunks
            .iter()
            .all(|chunk| chunk.chars().count() <= TELEGRAM_MAX_LEN));
    }
}


#[cfg(test)]
mod max_chunks_tests {
    use super::*;

    fn make_text(chars: usize) -> String {
        // 每 20 字一个句号，方便按句切
        let mut s = String::new();
        let mut n = 0;
        while s.chars().count() < chars {
            s.push_str("这是一句测试用的话。");
            n += 1;
            if n > 2000 { break; }
        }
        s
    }

    #[test]
    fn short_text_single_chunk() {
        let chunks = split_for_stream("一句话回复", 200);
        assert_eq!(chunks.len(), 1);
    }

    #[test]
    fn medium_splits_into_few() {
        let chunks = split_for_stream(&make_text(600), 200);
        assert!(chunks.len() >= 2 && chunks.len() <= 4, "实际 {}", chunks.len());
    }

    #[test]
    fn huge_capped_at_ten() {
        let chunks = split_for_stream(&make_text(3000), 200);
        assert!(chunks.len() <= MAX_CHUNKS, "超过 10 条: {}", chunks.len());
        // 内容不丢
        let joined: usize = chunks.iter().map(|c| c.chars().count()).sum();
        assert!(joined >= 2900, "内容丢失: {}", joined);
    }
}
