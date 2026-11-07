//! 流式回复分块与编辑节流（对标 gemini `utils/stream_reply.py`）。
//! 不依赖 Telegram API，便于单测。

const TELEGRAM_MAX_LEN: usize = 4096;
/// 一条回复最多拆成几条消息。
///
/// 照抄大肥鱼：一轮里别刷屏，**一般一条，最多三条**（`QQAgentPlan.mjs:163-181`）。
const MAX_CHUNKS: usize = 3;
/// 一个切点至少要切出 `limit / 3` 个字符才值得成条，否则宁可整条发。
const MIN_CHUNK_DIVISOR: usize = 3;

fn is_sentence_end(ch: char) -> bool {
    matches!(ch, '。' | '！' | '？' | '；' | '…' | '!' | '?' | ';')
}

pub fn ensure_telegram_text(text: &str) -> String {
    text.trim().to_string()
}

/// 在 `[start, start + limit)` 里找一个「完整」切点。
///
/// 照抄大肥鱼：「每条是完整的一句或一段，不按标点硬拆」（`QQAgentPlan.mjs:346`）。
/// 候选只有两种：句末标点之后、换行处；且必须切出至少 `limit / 3` 个字符。
/// 两个候选都合法时取更靠后的一个，尽量少分条。
fn find_break(chars: &[char], start: usize, limit: usize) -> Option<usize> {
    let end = (start + limit).min(chars.len());
    let window = &chars[start..end];
    let min_advance = (limit / MIN_CHUNK_DIVISOR).max(1);

    let after_sentence = window
        .iter()
        .rposition(|ch| is_sentence_end(*ch))
        .map(|offset| start + offset + 1)
        .filter(|position| position - start >= min_advance);
    let at_newline = window
        .iter()
        .rposition(|ch| *ch == '\n')
        .map(|offset| start + offset)
        .filter(|position| position - start >= min_advance);

    match (after_sentence, at_newline) {
        (Some(sentence), Some(newline)) => Some(sentence.max(newline)),
        (Some(sentence), None) => Some(sentence),
        (None, Some(newline)) => Some(newline),
        (None, None) => None,
    }
}

fn push_chunk(chunks: &mut Vec<String>, chars: &[char]) {
    let chunk: String = chars.iter().collect();
    let trimmed = chunk.trim();
    if !trimmed.is_empty() {
        chunks.push(trimmed.to_string());
    }
}

/// 超长且一个完整切点都没有、又超出 Telegram 单条上限时，只能按 4096 硬切。
fn hard_wrap(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let end = (start + TELEGRAM_MAX_LEN).min(chars.len());
        push_chunk(&mut out, &chars[start..end]);
        start = end;
    }
    out
}

/// 按「完整句子」把回复拆成最多 `MAX_CHUNKS` 条消息。
///
/// 语义（照抄大肥鱼）：
/// - **一条优先**：不超过 `threshold` 就直接一条；
/// - 只在句末标点后或换行处切，切点太靠前（会碎成极短一条）就不切；
/// - 找不到合适切点又没超过 Telegram 单条上限时，**整条发出去**（宁可一条长，不要碎）；
/// - 超过 `MAX_CHUNKS` 条时多余的并进最后一条。
pub fn split_for_stream(text: &str, threshold: usize) -> Vec<String> {
    let content = ensure_telegram_text(text);
    if content.is_empty() {
        return Vec::new();
    }
    let limit = threshold.clamp(1, TELEGRAM_MAX_LEN);
    let chars: Vec<char> = content.chars().collect();
    if chars.len() <= limit {
        return vec![content];
    }

    let mut chunks = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let remaining = chars.len() - start;
        if remaining <= limit {
            push_chunk(&mut chunks, &chars[start..]);
            break;
        }
        match find_break(&chars, start, limit) {
            Some(end) => {
                push_chunk(&mut chunks, &chars[start..end]);
                start = end;
                while start < chars.len() && chars[start] == '\n' {
                    start += 1;
                }
            }
            None => {
                // 切了也是碎片：整条发（除非单条塞不进 Telegram）。
                if remaining <= TELEGRAM_MAX_LEN {
                    push_chunk(&mut chunks, &chars[start..]);
                    break;
                }
                let end = start + TELEGRAM_MAX_LEN;
                push_chunk(&mut chunks, &chars[start..end]);
                start = end;
            }
        }
    }

    // 兜底：硬切场景下仍可能超过 MAX_CHUNKS，把多余的并进最后一条。
    if chunks.len() > MAX_CHUNKS {
        let tail: Vec<String> = chunks.split_off(MAX_CHUNKS - 1);
        let merged = tail.join("");
        if merged.chars().count() <= TELEGRAM_MAX_LEN {
            chunks.push(merged);
        } else {
            // 合并后超过 Telegram 单条上限，改回硬切，保证发得出去。
            chunks.extend(hard_wrap(&merged));
        }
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
        // 每 9 字一个句号，方便按句切
        let mut s = String::new();
        let mut n = 0;
        while s.chars().count() < chars {
            s.push_str("这是一句测试用的话。");
            n += 1;
            if n > 2000 {
                break;
            }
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
        assert!(
            chunks.len() >= 2 && chunks.len() <= MAX_CHUNKS,
            "实际 {}",
            chunks.len()
        );
    }

    #[test]
    fn huge_capped_at_max_chunks() {
        let chunks = split_for_stream(&make_text(3000), 200);
        assert!(
            chunks.len() <= MAX_CHUNKS,
            "超过 {MAX_CHUNKS} 条: {}",
            chunks.len()
        );
        // 内容不丢
        let joined: usize = chunks.iter().map(|c| c.chars().count()).sum();
        assert!(joined >= 2900, "内容丢失: {}", joined);
    }

    #[test]
    fn long_text_stays_within_three_chunks_and_ends_cleanly() {
        let text = make_text(300);
        let chunks = split_for_stream(&text, 120);
        assert!(chunks.len() <= 3, "分太碎: {}", chunks.len());
        assert!(chunks.len() >= 2, "300 字只切了 1 条");
        for chunk in chunks.iter().take(chunks.len() - 1) {
            let last = chunk.chars().last().unwrap_or(' ');
            assert!(
                is_sentence_end(last) || last == '\n',
                "非末条结尾不完整: {chunk}"
            );
        }
    }

    #[test]
    fn no_break_point_keeps_single_chunk() {
        // 无标点无换行：切了只会得到碎片，整条发。
        let text = "字".repeat(300);
        let chunks = split_for_stream(&text, 120);
        assert_eq!(chunks.len(), 1, "不该硬拆: {:?}", chunks.len());
        assert_eq!(chunks[0].chars().count(), 300);
    }
}
