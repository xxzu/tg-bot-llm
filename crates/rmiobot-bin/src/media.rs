use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use rmiobot_agent::LlmRuntime;
use serde::Deserialize;
use teloxide::net::Download;
use teloxide::prelude::*;
use teloxide::types::FileId;

pub(crate) async fn download_limited(
    bot: &Bot,
    file_id: &FileId,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    const GET_FILE_ATTEMPTS: u32 = 3;
    let mut last_error = None;
    let mut file = None;
    for attempt in 1..=GET_FILE_ATTEMPTS {
        match bot.get_file(file_id.clone()).await {
            Ok(value) => {
                file = Some(value);
                break;
            }
            Err(error) => {
                last_error = Some(error);
                if attempt < GET_FILE_ATTEMPTS {
                    tokio::time::sleep(std::time::Duration::from_millis(200 * u64::from(attempt)))
                        .await;
                }
            }
        }
    }
    let file = file.ok_or_else(|| {
        anyhow!(
            "获取文件失败（已重试 {GET_FILE_ATTEMPTS} 次）: {}",
            last_error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "未知错误".to_string())
        )
    })?;
    let mut stream = bot.download_file_stream(&file.path);
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("下载文件失败")?;
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(anyhow!("媒体文件超过 {} MiB 限制", max_bytes / 1024 / 1024));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ImageModerationDecision {
    pub violation: bool,
    #[serde(rename = "type")]
    pub violation_type: String,
    pub confidence: f64,
    #[serde(default)]
    pub reason: String,
}

fn parse_moderation_decision(raw: &str) -> Result<ImageModerationDecision> {
    let start = raw.find('{').ok_or_else(|| anyhow!("审核结果缺少 JSON"))?;
    let end = raw.rfind('}').ok_or_else(|| anyhow!("审核结果缺少 JSON"))?;
    if end < start {
        return Err(anyhow!("审核结果 JSON 无效"));
    }
    serde_json::from_str(&raw[start..=end]).context("审核结果 JSON 解析失败")
}

pub async fn moderate_group_photo(
    bot: &Bot,
    msg: &Message,
    media_max_bytes: usize,
    llm: &LlmRuntime,
) -> Result<ImageModerationDecision> {
    let photo = msg
        .photo()
        .and_then(|photos| photos.last())
        .ok_or_else(|| anyhow!("消息不含图片"))?;
    let bytes = download_limited(bot, &photo.file.id, media_max_bytes).await?;
    let caption = msg.caption().unwrap_or("（无）");
    let prompt = format!(
        "你是 Telegram 群图片安全审核器。判断图片及说明是否包含垃圾广告、诈骗、色情、赌博或其他明显违规。\
         只返回一个 JSON 对象，不要 Markdown：\
         {{\"violation\":true或false,\"type\":\"none|spam|scam|porno|gambling|other\",\
         \"confidence\":0到1,\"reason\":\"不超过40字\"}}。图片说明：{caption}"
    );
    let raw = llm.vision(None, &prompt, &bytes, "image/jpeg", 45).await?;
    parse_moderation_decision(&raw)
}

pub async fn describe_photo(
    bot: &Bot,
    msg: &Message,
    media_max_bytes: usize,
    llm: &LlmRuntime,
    chat_id: i64,
) -> Result<String> {
    let photo = msg
        .photo()
        .and_then(|photos| photos.last())
        .ok_or_else(|| anyhow!("消息不含图片"))?;
    let bytes = download_limited(bot, &photo.file.id, media_max_bytes).await?;
    // 视觉路径不带 system prompt（vision_target 签名无 system 参数），
    // 所以把语气约束拼进 user prompt，避免模型输出"简要描述/文字内容"这类报告体。
    const VISION_STYLE: &str = "\n\n按你平时的语气回答，像跟群友说「你看这个」：口语化、短句。\
不要写「简要描述」「文字内容」「图片内容」这类报告小标题，\
不要用 Markdown 加粗、不要列项目符号，不要写总结。";
    let base = msg
        .caption()
        .map(str::trim)
        .filter(|caption| !caption.is_empty())
        .unwrap_or("看看这张图，说说是什么、有什么值得注意的。");
    let prompt = format!("{base}{VISION_STYLE}");
    llm.vision(Some(chat_id), &prompt, &bytes, "image/jpeg", 60)
        .await
        .map_err(Into::into)
}

pub async fn describe_sticker(
    bot: &Bot,
    msg: &Message,
    media_max_bytes: usize,
    llm: &LlmRuntime,
    chat_id: i64,
) -> Result<String> {
    let sticker = msg.sticker().ok_or_else(|| anyhow!("消息不含表情包"))?;
    let bytes = download_sticker_image(bot, msg, media_max_bytes).await?;
    let mime_type = image_mime_type(&bytes);
    let emoji = sticker.emoji.as_deref().unwrap_or("未知");
    let prompt = format!(
        "请用一句简短中文理解这个 Telegram 表情包表达的画面、情绪和聊天含义。不要描述文件格式，不要编造看不到的细节。关联 emoji：{emoji}"
    );
    llm.vision(Some(chat_id), &prompt, &bytes, mime_type, 45)
        .await
        .map_err(Into::into)
}

pub async fn download_sticker_image(
    bot: &Bot,
    msg: &Message,
    media_max_bytes: usize,
) -> Result<Vec<u8>> {
    let sticker = msg.sticker().ok_or_else(|| anyhow!("消息不含表情包"))?;
    let file_id = if sticker.is_static() {
        &sticker.file.id
    } else {
        &sticker
            .thumbnail
            .as_ref()
            .ok_or_else(|| anyhow!("动态表情包没有可理解的缩略图"))?
            .file
            .id
    };
    download_limited(bot, file_id, media_max_bytes).await
}

fn image_mime_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else {
        "image/webp"
    }
}

pub async fn transcribe_voice(
    bot: &Bot,
    msg: &Message,
    media_max_bytes: usize,
    llm: &LlmRuntime,
) -> Result<String> {
    let voice = msg.voice().ok_or_else(|| anyhow!("消息不含语音"))?;
    let bytes = download_limited(bot, &voice.file.id, media_max_bytes).await?;
    llm.transcribe(bytes, "voice.ogg", 60)
        .await
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_fenced_moderation_json() {
        let decision = parse_moderation_decision(
            "```json\n{\"violation\":true,\"type\":\"scam\",\"confidence\":0.97,\"reason\":\"二维码诈骗\"}\n```",
        )
        .expect("decision");
        assert!(decision.violation);
        assert_eq!(decision.violation_type, "scam");
        assert_eq!(decision.confidence, 0.97);
    }
}
