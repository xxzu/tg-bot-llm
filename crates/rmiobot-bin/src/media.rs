use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use rmiobot_agent::OpenAiClient;
use rmiobot_config::AgentConfig;
use serde::Deserialize;
use teloxide::net::Download;
use teloxide::prelude::*;
use teloxide::types::FileId;

async fn download_limited(bot: &Bot, file_id: &FileId, max_bytes: usize) -> Result<Vec<u8>> {
    let file = bot
        .get_file(file_id.clone())
        .await
        .context("获取文件失败")?;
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

pub fn resolve_vision_model(agent: &AgentConfig, selected: Option<&str>) -> Option<String> {
    if !agent.vision_model.trim().is_empty() {
        return Some(agent.vision_model.clone());
    }
    if let Some(selected) = selected {
        if agent.models.iter().any(|model| {
            model.id == selected && model.capabilities.iter().any(|cap| cap == "vision")
        }) {
            return Some(selected.to_string());
        }
    }
    agent
        .models
        .iter()
        .find(|model| model.capabilities.iter().any(|cap| cap == "vision"))
        .map(|model| model.id.clone())
}

fn capability_candidates(
    client: &OpenAiClient,
    agent: &AgentConfig,
    selected_model: &str,
    capability: &str,
) -> Vec<rmiobot_agent::ModelTarget> {
    let fallbacks = agent
        .models
        .iter()
        .filter(|model| {
            model.id != selected_model
                && model
                    .capabilities
                    .iter()
                    .any(|candidate| candidate == capability)
        })
        .map(|model| model.id.clone())
        .collect::<Vec<_>>();
    client
        .provider_router()
        .candidates(selected_model, &fallbacks, &[capability])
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
    agent: &AgentConfig,
    client: &OpenAiClient,
) -> Result<ImageModerationDecision> {
    let photo = msg
        .photo()
        .and_then(|photos| photos.last())
        .ok_or_else(|| anyhow!("消息不含图片"))?;
    let bytes = download_limited(bot, &photo.file.id, agent.media_max_bytes).await?;
    let model = resolve_vision_model(agent, None)
        .ok_or_else(|| anyhow!("当前没有配置支持 vision 的模型"))?;
    let caption = msg.caption().unwrap_or("（无）");
    let prompt = format!(
        "你是 Telegram 群图片安全审核器。判断图片及说明是否包含垃圾广告、诈骗、色情、赌博或其他明显违规。\
         只返回一个 JSON 对象，不要 Markdown：\
         {{\"violation\":true或false,\"type\":\"none|spam|scam|porno|gambling|other\",\
         \"confidence\":0到1,\"reason\":\"不超过40字\"}}。图片说明：{caption}"
    );
    let targets = capability_candidates(client, agent, &model, "vision");
    let raw = client
        .vision_routed(&targets, &prompt, &bytes, "image/jpeg", 45)
        .await?;
    parse_moderation_decision(&raw)
}

pub async fn describe_photo(
    bot: &Bot,
    msg: &Message,
    agent: &AgentConfig,
    client: &OpenAiClient,
    selected_model: Option<&str>,
) -> Result<String> {
    let photo = msg
        .photo()
        .and_then(|photos| photos.last())
        .ok_or_else(|| anyhow!("消息不含图片"))?;
    let bytes = download_limited(bot, &photo.file.id, agent.media_max_bytes).await?;
    let model = resolve_vision_model(agent, selected_model)
        .ok_or_else(|| anyhow!("当前没有配置支持 vision 的模型"))?;
    let prompt = msg
        .caption()
        .filter(|caption| !caption.trim().is_empty())
        .unwrap_or("请用中文简要描述并回答这张图片。");
    let targets = capability_candidates(client, agent, &model, "vision");
    client
        .vision_routed(&targets, prompt, &bytes, "image/jpeg", 60)
        .await
        .map_err(Into::into)
}

pub async fn transcribe_voice(
    bot: &Bot,
    msg: &Message,
    agent: &AgentConfig,
    client: &OpenAiClient,
) -> Result<String> {
    let voice = msg.voice().ok_or_else(|| anyhow!("消息不含语音"))?;
    let bytes = download_limited(bot, &voice.file.id, agent.media_max_bytes).await?;
    let targets = capability_candidates(client, agent, &agent.transcription_model, "transcription");
    client
        .transcribe_routed(&targets, &bytes, "voice.ogg", 60)
        .await
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmiobot_config::AgentModelConfig;

    #[test]
    fn vision_model_prefers_explicit_then_capability() {
        let mut agent = AgentConfig {
            models: vec![AgentModelConfig {
                id: "vision-a".into(),
                provider: String::new(),
                upstream_id: String::new(),
                label: String::new(),
                capabilities: vec!["vision".into()],
            }],
            ..AgentConfig::default()
        };
        assert_eq!(resolve_vision_model(&agent, None), Some("vision-a".into()));
        agent.vision_model = "vision-fixed".into();
        assert_eq!(
            resolve_vision_model(&agent, Some("vision-a")),
            Some("vision-fixed".into())
        );
    }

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
