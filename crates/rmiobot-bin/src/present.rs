use rand::rngs::StdRng;
use rand::SeedableRng;
use rmiobot_config::PerformanceConfig;
use rmiobot_core::{ChatType, ReplyDeliveryMode};
use rmiobot_pipeline::{
    ensure_telegram_text, limit_reply, needs_finalize_split, present_plan, should_edit_stream,
    split_for_stream, stream_preview,
};
use std::time::Instant;
use teloxide::prelude::*;
use teloxide::sugar::request::RequestReplyExt;
use teloxide::types::{ChatAction, MessageId, ParseMode};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{sleep, Duration};
use tracing::{info, warn};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeliveryReceipt {
    pub sent: bool,
    pub last_message_id: Option<i32>,
}

impl DeliveryReceipt {
    fn from_message(message: &Message) -> Self {
        Self {
            sent: true,
            last_message_id: Some(message.id.0),
        }
    }
}

fn typing_interval(configured: f64) -> Duration {
    Duration::from_secs_f64(configured.clamp(1.0, 4.5))
}

/// 将模型常见的 Markdown（`**粗体**`、`` `代码` ``、`*斜体*`）转换为
/// Telegram HTML。统一在发送和编辑出口处理，避免流式消息与普通消息表现不一致。
fn markdown_to_telegram_html(input: &str) -> String {
    let mut output = String::new();
    let mut in_code_block = false;
    let lines: Vec<&str> = input.lines().collect();
    let mut footnotes = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let raw_line = lines[index];
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            if in_code_block {
                output.push_str("</pre>\n");
            } else {
                output.push_str("<pre>");
            }
            in_code_block = !in_code_block;
            index += 1;
            continue;
        }
        if in_code_block {
            output.push_str(&escape_html(raw_line));
            output.push('\n');
            index += 1;
            continue;
        }

        if let Some((id, text)) = parse_footnote_definition(trimmed) {
            footnotes.push((id, text));
            index += 1;
            continue;
        }

        if index + 1 < lines.len()
            && is_table_row(trimmed)
            && is_table_separator(lines[index + 1].trim())
        {
            output.push_str("<pre>");
            while index < lines.len() && is_table_row(lines[index].trim()) {
                let source_row = lines[index].trim();
                if !is_table_separator(source_row) {
                    let row = normalize_table_row(source_row);
                    output.push_str(&escape_html(&row));
                    output.push('\n');
                }
                index += 1;
            }
            output.push_str("</pre>\n");
            continue;
        }

        if trimmed
            .chars()
            .all(|ch| ch == '-' || ch == '_' || ch == '*')
            && trimmed.len() >= 3
        {
            output.push_str("────────────\n");
            index += 1;
            continue;
        }

        let mut line = replace_footnote_refs(trimmed);
        let heading = line.chars().take_while(|ch| *ch == '#').count();
        if (1..=6).contains(&heading) && line.as_bytes().get(heading) == Some(&b' ') {
            line = line[heading + 1..].trim().to_string();
            output.push_str("<b>");
            output.push_str(&render_inline(&line));
            output.push_str("</b>\n");
            index += 1;
            continue;
        }

        for marker in ["*   ", "* ", "- ", "+ "] {
            if let Some(rest) = line.strip_prefix(marker) {
                let bullet = if let Some(rest) = rest.strip_prefix("[x] ") {
                    format!("☑ {rest}")
                } else if let Some(rest) = rest.strip_prefix("[ ] ") {
                    format!("☐ {rest}")
                } else {
                    format!("• {rest}")
                };
                line = bullet;
                break;
            }
        }
        if let Some(rest) = line.strip_prefix("> ") {
            line = format!("<blockquote>{}</blockquote>", render_inline(rest));
            output.push_str(&line);
            output.push('\n');
            index += 1;
            continue;
        }
        output.push_str(&render_inline(&line));
        output.push('\n');
        index += 1;
    }
    if in_code_block {
        output.push_str("</pre>");
    }
    if !footnotes.is_empty() {
        output.push_str("\n\n<blockquote><b>脚注</b>\n");
        for (id, text) in footnotes {
            output.push_str(&format!("〔{id}〕 {}\n", render_inline(&text)));
        }
        output.push_str("</blockquote>");
    }
    output.trim_end_matches('\n').to_string()
}

fn parse_footnote_definition(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("[^")?;
    let (id, text) = rest.split_once("]: ")?;
    Some((id.trim().to_string(), text.trim().to_string()))
}

fn replace_footnote_refs(input: &str) -> String {
    let mut output = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("[^") {
        output.push_str(&rest[..start]);
        let candidate = &rest[start + 2..];
        let Some(end) = candidate.find(']') else {
            output.push_str(&rest[start..]);
            return output;
        };
        let id = candidate[..end].trim();
        if id.is_empty() {
            output.push_str("[^]");
        } else {
            output.push_str(&format!("〔{id}〕"));
        }
        rest = &candidate[end + 1..];
    }
    output.push_str(rest);
    output
}

fn is_table_row(line: &str) -> bool {
    line.matches('|').count() >= 2
}

fn is_table_separator(line: &str) -> bool {
    is_table_row(line)
        && line.trim_matches('|').split('|').all(|cell| {
            cell.trim().trim_matches(':').chars().all(|ch| ch == '-') && cell.trim().len() >= 3
        })
}

fn normalize_table_row(line: &str) -> String {
    line.trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" │ ")
}

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn render_inline(input: &str) -> String {
    let escaped = escape_html(input);
    let escaped = replace_links(&escaped);
    let escaped = replace_delimited(&escaped, "`", "<code>", "</code>");
    let escaped = replace_delimited(&escaped, "**", "<b>", "</b>");
    let escaped = replace_delimited(&escaped, "~~", "<s>", "</s>");
    replace_delimited(&escaped, "*", "<i>", "</i>")
}

fn replace_links(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('[') {
        output.push_str(&rest[..start]);
        let candidate = &rest[start..];
        let Some(label_end) = candidate.find("](") else {
            output.push_str(candidate);
            return output;
        };
        let url_start = label_end + 2;
        let Some(url_end_rel) = candidate[url_start..].find(')') else {
            output.push_str(candidate);
            return output;
        };
        let url_end = url_start + url_end_rel;
        let label = &candidate[1..label_end];
        let url = &candidate[url_start..url_end];
        if !(url.starts_with("https://") || url.starts_with("http://") || url.starts_with("tg://"))
        {
            output.push_str(&candidate[..url_end + 1]);
        } else {
            output.push_str("<a href=\"");
            output.push_str(url);
            output.push_str("\">");
            output.push_str(label);
            output.push_str("</a>");
        }
        rest = &candidate[url_end + 1..];
    }
    output.push_str(rest);
    output
}

fn replace_delimited(input: &str, marker: &str, open: &str, close: &str) -> String {
    if input.matches(marker).count() < 2 {
        return input.to_string();
    }
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    let mut opened = false;
    while let Some(index) = rest.find(marker) {
        output.push_str(&rest[..index]);
        output.push_str(if opened { close } else { open });
        opened = !opened;
        rest = &rest[index + marker.len()..];
    }
    if opened {
        // 奇数个标记通常是流式中间态，保留原文，避免 Telegram 拒绝整条消息。
        input.to_string()
    } else {
        output.push_str(rest);
        output
    }
}

/// 立即发送一次 typing，并在模型/工具执行期间持续保活。
/// 调用方在 pipeline 返回后 abort + await 此任务。
pub async fn start_typing_keepalive(
    bot: &Bot,
    chat_id: ChatId,
    configured_interval_sec: f64,
) -> JoinHandle<()> {
    if let Err(error) = bot.send_chat_action(chat_id, ChatAction::Typing).await {
        warn!(?error, chat_id = chat_id.0, "首次发送 typing 状态失败");
    }
    let bot = bot.clone();
    let interval = typing_interval(configured_interval_sec);
    tokio::spawn(async move {
        loop {
            sleep(interval).await;
            if let Err(error) = bot.send_chat_action(chat_id, ChatAction::Typing).await {
                warn!(?error, chat_id = chat_id.0, "typing 状态保活失败");
            }
        }
    })
}

/// 发送前的唯一出口。`max_reply_chars` 来自 `agent.reply_max_chars`：
/// 照抄大肥鱼 `QQPersona.limited()`，先压空白、回退句末标点、再硬切补省略号。
#[allow(clippy::too_many_arguments)]
pub async fn send_pipeline_reply(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: Option<Message>,
    reply: &str,
    chat_type: ChatType,
    delivery_mode: ReplyDeliveryMode,
    max_reply_chars: usize,
    perf: &PerformanceConfig,
) -> ResponseResult<DeliveryReceipt> {
    let limited = limit_reply(reply, max_reply_chars);
    let reply = limited.as_str();
    if reply.trim().is_empty() {
        return Ok(DeliveryReceipt::default());
    }
    // 回声治理：单字/纯语气词回复没有信息量，且会强化模型的复用习惯，直接不发。
    if is_low_content_reply(reply) {
        tracing::debug!(target: "rmiobot::present", reply = %reply, "skipped low-content reply");
        return Ok(DeliveryReceipt::default());
    }

    if delivery_mode == ReplyDeliveryMode::Stream {
        return send_stream_reply(bot, chat_id, reply_to, reply, perf).await;
    }

    let mut rng = StdRng::seed_from_u64(0);
    let ctx = rmiobot_core::IncomingChatContext {
        user_id: 0,
        sender_name: None,
        sender_username: None,
        chat_id: chat_id.0,
        chat_type,
        trusted_chat: None,
        message_id: 0,
        message_text: String::new(),
        reply_to_message_id: None,
        reply_to_user_id: None,
        reply_to_sender_name: None,
        reply_to_message_text: None,
        operator_is_anonymous_admin: false,
        has_voice: false,
        is_reply_to_bot: false,
        is_mention: false,
        has_wake_word: false,
        has_nickname_wake: false,
        is_follow_up: false,
        trigger_kind: rmiobot_core::TriggerKind::Explicit,
    };

    let plan = present_plan(&ctx, reply, ReplyDeliveryMode::MultiSegment, perf, &mut rng);

    if plan.segments.is_empty() {
        return Ok(DeliveryReceipt::default());
    }

    if plan.segments.len() == 1 || plan.delays.is_empty() {
        let message = send_one(bot, chat_id, reply_to, &plan.segments[0]).await?;
        return Ok(DeliveryReceipt::from_message(&message));
    }

    let mut receipt = DeliveryReceipt::default();
    for (i, segment) in plan.segments.iter().enumerate() {
        if i > 0 {
            let delay = plan.delays.get(i).copied().unwrap_or(0.0);
            if delay > 0.0 {
                sleep(Duration::from_secs_f64(delay.min(10.0))).await;
            }
        }
        let message = send_one(bot, chat_id, None, segment).await?;
        receipt = DeliveryReceipt::from_message(&message);
    }
    Ok(receipt)
}

/// 流式预览同样受发送前长度上限约束：先 `limit_reply`，再按单条上限裁。
fn limited_preview(content: &str, max_reply_chars: usize, perf: &PerformanceConfig) -> String {
    stream_preview(
        &limit_reply(content, max_reply_chars),
        perf.stream_split_threshold,
    )
}

/// 消费 Provider 的真实增量 token，并按 Telegram 限频要求节流编辑。
/// 返回是否已经发送过消息；失败时调用方仍可用完整回答走普通发送回退。
pub async fn send_live_stream(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: Option<Message>,
    mut rx: mpsc::Receiver<String>,
    max_reply_chars: usize,
    perf: &PerformanceConfig,
) -> DeliveryReceipt {
    let started = Instant::now();
    let mut content = String::new();
    let mut placeholder: Option<Message> = None;
    let mut last_edit = Instant::now();
    let mut last_rendered = String::new();
    let mut chunks_received = 0_u64;
    let mut edits = 0_u64;
    let mut ttft_ms = None;

    while let Some(token) = rx.recv().await {
        chunks_received += 1;
        if ttft_ms.is_none() && !token.trim().is_empty() {
            ttft_ms = Some(started.elapsed().as_millis() as u64);
        }
        content.push_str(&token);
        if content.trim().is_empty() {
            continue;
        }

        if placeholder.is_none() {
            let request = bot
                .send_message(
                    chat_id,
                    markdown_to_telegram_html(&limited_preview(
                        &content,
                        max_reply_chars,
                        perf,
                    )),
                )
                .parse_mode(ParseMode::Html);
            let sent = if let Some(message) = reply_to.as_ref() {
                request.reply_to(message.id).await
            } else {
                request.await
            };
            match sent {
                Ok(message) => {
                    last_rendered = markdown_to_telegram_html(&limited_preview(
                        &content,
                        max_reply_chars,
                        perf,
                    ));
                    placeholder = Some(message);
                    last_edit = Instant::now();
                }
                Err(error) => {
                    warn!(?error, chat_id = chat_id.0, "发送首个流式消息失败");
                    return DeliveryReceipt::default();
                }
            }
            continue;
        }

        let elapsed = last_edit.elapsed().as_secs_f64();
        if should_edit_stream(
            content.chars().count(),
            elapsed,
            perf.stream_edit_interval_sec,
            false,
        ) {
            let rendered =
                markdown_to_telegram_html(&limited_preview(&content, max_reply_chars, perf));
            if let Some(message) = placeholder.as_ref() {
                if rendered != last_rendered {
                    match bot
                        .edit_message_text(chat_id, message.id, rendered.clone())
                        .parse_mode(ParseMode::Html)
                        .await
                    {
                        Ok(_) => {
                            edits += 1;
                            last_rendered = rendered;
                            last_edit = Instant::now();
                        }
                        Err(error) => {
                            warn!(?error, chat_id = chat_id.0, "编辑流式消息失败");
                        }
                    }
                }
            }
        }
    }

    let Some(message) = placeholder else {
        return DeliveryReceipt::default();
    };
    let mut receipt = DeliveryReceipt::from_message(&message);
    // 流式期间每个预览都过 limit_reply，收尾也必须再过一遍，
    // 否则最后几个 token 会把超长尾巴重新写回去。
    let limited_final = limit_reply(&content, max_reply_chars);
    let final_content = ensure_telegram_text(&limited_final);
    if final_content.is_empty() {
        return receipt;
    }
    let chunks = split_for_stream(&final_content, perf.stream_split_threshold);
    if let Some(first) = chunks.first() {
        if first != &last_rendered {
            let _ = bot
                .edit_message_text(chat_id, message.id, markdown_to_telegram_html(first))
                .parse_mode(ParseMode::Html)
                .await;
        }
    }
    for part in chunks.iter().skip(1) {
        match bot
            .send_message(chat_id, markdown_to_telegram_html(part))
            .parse_mode(ParseMode::Html)
            .await
        {
            Ok(message) => receipt = DeliveryReceipt::from_message(&message),
            Err(error) => {
                warn!(?error, chat_id = chat_id.0, "发送后续流式消息失败");
                return DeliveryReceipt {
                    sent: false,
                    ..receipt
                };
            }
        }
    }
    info!(
        chat_id = chat_id.0,
        ttft_ms = ttft_ms.unwrap_or_default(),
        total_ms = started.elapsed().as_millis() as u64,
        chunks = chunks_received,
        chars = content.chars().count(),
        edits,
        messages = chunks.len(),
        "Telegram 真流式回复完成"
    );
    receipt
}

async fn send_one(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: Option<Message>,
    text: &str,
) -> ResponseResult<Message> {
    if let Some(msg) = reply_to {
        let sent = bot
            .send_message(chat_id, markdown_to_telegram_html(text))
            .parse_mode(ParseMode::Html)
            .reply_to(msg.id)
            .await?;
        Ok(sent)
    } else {
        let sent = bot
            .send_message(chat_id, markdown_to_telegram_html(text))
            .parse_mode(ParseMode::Html)
            .await?;
        Ok(sent)
    }
}

/// 流式占位 + edit 节流（对标 gemini `stream_to_telegram_message`）。
async fn send_stream_reply(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: Option<Message>,
    full_text: &str,
    perf: &PerformanceConfig,
) -> ResponseResult<DeliveryReceipt> {
    let content = ensure_telegram_text(full_text);
    if content.is_empty() {
        return Ok(DeliveryReceipt::default());
    }

    let placeholder = if let Some(msg) = reply_to {
        bot.send_message(chat_id, "思考中…")
            .reply_to(msg.id)
            .await?
    } else {
        bot.send_message(chat_id, "思考中…").await?
    };

    let threshold = perf.stream_split_threshold;
    let preview = stream_preview(&content, threshold);
    bot.edit_message_text(chat_id, placeholder.id, markdown_to_telegram_html(&preview))
        .parse_mode(ParseMode::Html)
        .await?;

    let mut receipt = DeliveryReceipt::from_message(&placeholder);
    if needs_finalize_split(&content, threshold) {
        let chunks = split_for_stream(&content, threshold);
        if let Some(first) = chunks.first() {
            bot.edit_message_text(chat_id, placeholder.id, markdown_to_telegram_html(first))
                .parse_mode(ParseMode::Html)
                .await?;
        }
        for part in chunks.iter().skip(1) {
            sleep(Duration::from_millis(300)).await;
            let message = bot
                .send_message(chat_id, markdown_to_telegram_html(part))
                .parse_mode(ParseMode::Html)
                .await?;
            receipt = DeliveryReceipt::from_message(&message);
        }
    } else {
        simulate_stream_edits(bot, chat_id, placeholder.id, &content, perf).await?;
    }
    Ok(receipt)
}

async fn simulate_stream_edits(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    content: &str,
    perf: &PerformanceConfig,
) -> ResponseResult<()> {
    let chars: Vec<char> = content.chars().collect();
    if chars.is_empty() {
        return Ok(());
    }
    let step = (chars.len() / 4).max(1);
    let mut last_edit = Instant::now();
    let mut first = true;
    for end in (step..=chars.len()).step_by(step) {
        let slice: String = chars[..end].iter().collect();
        let elapsed = last_edit.elapsed().as_secs_f64();
        if should_edit_stream(slice.len(), elapsed, perf.stream_edit_interval_sec, first) {
            let preview =
                markdown_to_telegram_html(&stream_preview(&slice, perf.stream_split_threshold));
            let _ = bot
                .edit_message_text(chat_id, message_id, preview)
                .parse_mode(ParseMode::Html)
                .await;
            last_edit = Instant::now();
            first = false;
        }
    }
    let final_text =
        markdown_to_telegram_html(&stream_preview(content, perf.stream_split_threshold));
    bot.edit_message_text(chat_id, message_id, final_text)
        .parse_mode(ParseMode::Html)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_is_rendered_as_safe_telegram_html() {
        let rendered = markdown_to_telegram_html("**粗体** `code` <tag>");
        assert_eq!(rendered, "<b>粗体</b> <code>code</code> &lt;tag&gt;");
    }

    #[test]
    fn markdown_headings_lists_and_rules_are_rendered() {
        let rendered = markdown_to_telegram_html("### 标题\n\n*   条目\n\n---");
        assert_eq!(rendered, "<b>标题</b>\n\n• 条目\n\n────────────");
    }

    #[test]
    fn markdown_links_quotes_strike_and_tasks_are_rendered_safely() {
        let rendered =
            markdown_to_telegram_html("> 引用\n- [x] 完成\n~~旧内容~~ [文档](https://example.com)");
        assert_eq!(
            rendered,
            "<blockquote>引用</blockquote>\n☑ 完成\n<s>旧内容</s> <a href=\"https://example.com\">文档</a>"
        );
    }

    #[test]
    fn markdown_tables_and_footnotes_are_downgraded_readably() {
        let rendered = markdown_to_telegram_html(
            "| 项目 | 状态 |\n| --- | --- |\n| 菜单 | 完成 |\n\n说明[^1]\n\n[^1]: 这是脚注",
        );
        assert!(rendered.contains("<pre>项目 │ 状态\n菜单 │ 完成\n</pre>"));
        assert!(rendered.contains("说明〔1〕"));
        assert!(rendered.contains("〔1〕 这是脚注"));
    }

    #[test]
    fn typing_interval_stays_below_telegram_expiry() {
        assert_eq!(typing_interval(0.0), Duration::from_secs(1));
        assert_eq!(typing_interval(4.0), Duration::from_secs(4));
        assert_eq!(typing_interval(99.0), Duration::from_secs_f64(4.5));
    }
}


/// 回声治理：判断回复是不是没有信息量的单字/语气词。
/// 这类回复既没内容，也会让模型在时间线里学到"这样回就行"，越学越僵。
/// 注意：有意义的单字（是/对/不/好/行…）要放行。
fn is_low_content_reply(reply: &str) -> bool {
    const FILLERS: &[&str] = &[
        "草", "6", "乐", "典", "绷", "哈", "哈哈", "哈哈哈", "哈哈哈哈", "hhhh",
        "嗯", "哦", "额", "啊", "呃", "嘿", "嘻", "呵", "晕", "服", "emmm",
        "确实", "绝了", "难绷", "蚌埠住了", "笑死", "好家伙", "有点东西", "泪目",
    ];
    const MEANINGFUL: &[&str] = &[
        "是", "对", "不", "好", "行", "有", "没", "能", "会", "要", "别", "等", "看",
    ];
    const PUNCT: &str = "，。！？、～~…, .!?：:；;\"'“”‘’()（）";

    let core: String = reply.chars().filter(|c| !PUNCT.contains(*c)).collect();
    let core = core.trim();
    if core.is_empty() {
        return true;
    }
    if FILLERS.iter().any(|f| f.eq_ignore_ascii_case(core)) {
        return true;
    }
    if core.chars().count() == 1 && !MEANINGFUL.contains(&core) {
        return true;
    }
    false
}

#[cfg(test)]
mod low_content_tests {
    use super::is_low_content_reply;

    #[test]
    fn filters_fillers() {
        for s in ["草", "6", "乐", "典", "绷", "哈哈", "哈哈哈", "草。", "确实", "笑死", "嗯。"] {
            assert!(is_low_content_reply(s), "应过滤: {s}");
        }
    }

    #[test]
    fn keeps_meaningful() {
        for s in [
            "是", "对", "不行", "好", "可以",
            "这图是个新闻截图，讲的是广东一位93岁老人补缴社保",
            "list 能改，tuple 不能改",
        ] {
            assert!(!is_low_content_reply(s), "应保留: {s}");
        }
    }
}
