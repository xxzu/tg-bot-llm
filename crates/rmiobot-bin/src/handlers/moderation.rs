//! 群管命令子集（对标 gemini group_admin）：
//! /del /warn /ban /unban /kick /mute /unmute。
//! 仅群管理员可用；目标取「回复的消息发送者」或数字 user_id 参数。

use crate::handlers::commands::require_group_admin;
use crate::state::AppState;
use teloxide::prelude::*;
use teloxide::types::{ChatPermissions, MessageId, UserId};
use tracing::warn;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModAction {
    Delete,
    Warn,
    Ban,
    Unban,
    Kick,
    Mute,
    Unmute,
}

impl ModAction {
    pub fn from_command(text: &str) -> Option<Self> {
        let cmd = text.split_whitespace().next()?;
        let cmd = cmd.split('@').next().unwrap_or(cmd);
        match cmd {
            "/del" => Some(Self::Delete),
            "/warn" => Some(Self::Warn),
            "/ban" => Some(Self::Ban),
            "/unban" => Some(Self::Unban),
            "/kick" => Some(Self::Kick),
            "/mute" => Some(Self::Mute),
            "/unmute" => Some(Self::Unmute),
            _ => None,
        }
    }
}

/// 解析禁言时长：支持 `30s`/`10m`/`2h`/`1d`，无单位按分钟；返回秒数。
pub fn parse_mute_duration(arg: Option<&str>) -> Option<u64> {
    let raw = arg?.trim();
    if raw.is_empty() {
        return None;
    }
    let (num_part, mult) = match raw.chars().last() {
        Some('s') => (&raw[..raw.len() - 1], 1u64),
        Some('m') => (&raw[..raw.len() - 1], 60),
        Some('h') => (&raw[..raw.len() - 1], 3600),
        Some('d') => (&raw[..raw.len() - 1], 86400),
        _ => (raw, 60),
    };
    let n: u64 = num_part.trim().parse().ok()?;
    Some(n.saturating_mul(mult))
}

/// 取目标 user：优先回复消息的发送者，其次命令参数中的数字 id。
pub(crate) fn resolve_target(msg: &Message) -> Option<(UserId, String)> {
    if let Some(reply) = msg.reply_to_message() {
        if let Some(u) = reply.from.as_ref() {
            let name = u
                .username
                .clone()
                .map(|n| format!("@{n}"))
                .unwrap_or_else(|| u.full_name());
            return Some((u.id, name));
        }
    }
    let text = msg.text().unwrap_or("");
    let arg = text.split_whitespace().nth(1)?;
    let id: u64 = arg.trim_start_matches('@').parse().ok()?;
    Some((UserId(id), id.to_string()))
}

pub async fn handle_moderation(
    bot: &Bot,
    msg: &Message,
    state: &AppState,
    action: ModAction,
) -> ResponseResult<()> {
    if msg.chat.is_private() {
        bot.send_message(msg.chat.id, "⚠️ 该命令仅在群组中可用。")
            .await?;
        return Ok(());
    }
    if !require_group_admin(bot, msg).await? {
        bot.send_message(msg.chat.id, "❌ 仅群管理员可使用群管命令。")
            .await?;
        return Ok(());
    }

    let target_info = resolve_target(msg);
    if action != ModAction::Delete && target_info.is_none() {
        bot.send_message(msg.chat.id, "请回复目标用户的消息，或附带数字 user_id。")
            .await?;
        return Ok(());
    }
    let target_message_id = msg.reply_to_message().map(|reply| reply.id);
    if action == ModAction::Delete && target_message_id.is_none() {
        bot.send_message(msg.chat.id, "请回复要删除的消息后再使用 /del。")
            .await?;
        return Ok(());
    }

    let chat_id = msg.chat.id;
    let operator_id = msg.from.as_ref().map(|user| user.id.0 as i64).unwrap_or(0);
    let (target, label) = target_info.unwrap_or((UserId(0), String::new()));
    let duration = (action == ModAction::Mute)
        .then(|| parse_mute_duration(msg.text().and_then(|text| text.split_whitespace().nth(2))))
        .flatten();
    let result_text = execute_moderation(
        bot,
        state,
        chat_id,
        operator_id,
        action,
        target,
        &label,
        target_message_id,
        duration,
    )
    .await;

    if action == ModAction::Delete {
        let _ = bot.delete_message(msg.chat.id, msg.id).await;
        return Ok(());
    }
    if let Err(e) = bot.send_message(chat_id, result_text).await {
        warn!(?e, "moderation 回执发送失败");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_moderation(
    bot: &Bot,
    state: &AppState,
    chat_id: ChatId,
    operator_id: i64,
    action: ModAction,
    target: UserId,
    label: &str,
    target_message_id: Option<MessageId>,
    mute_seconds: Option<u64>,
) -> String {
    match action {
        ModAction::Delete => {
            let Some(message_id) = target_message_id else {
                return "删除失败：目标消息不存在。".into();
            };
            if bot.delete_message(chat_id, message_id).await.is_ok() {
                "🗑 已删除目标消息。".into()
            } else {
                "删除失败（可能权限不足或消息已不存在）。".into()
            }
        }
        ModAction::Warn => {
            let n = state
                .warnings
                .increment_warning(chat_id.0, target.0 as i64)
                .await
                .unwrap_or(1);
            if let Err(error) = state
                .moderation
                .record_violation(chat_id.0, target.0 as i64, label, "", "manual", "warn")
                .await
            {
                warn!(?error, "手动警告记录保存失败");
            }
            format!("⚠️ 已警告 {label}（累计 {n} 次）。")
        }
        ModAction::Ban => {
            if bot.ban_chat_member(chat_id, target).await.is_ok() {
                if let Err(error) = state
                    .moderation
                    .record_ban(
                        chat_id.0,
                        target.0 as i64,
                        label,
                        "管理员手动封禁",
                        operator_id,
                        "manual",
                    )
                    .await
                {
                    warn!(?error, "手动封禁记录保存失败");
                }
                format!("🔨 已封禁 {label}。")
            } else {
                "封禁失败（可能权限不足）。".into()
            }
        }
        ModAction::Unban => {
            if bot
                .unban_chat_member(chat_id, target)
                .only_if_banned(true)
                .await
                .is_ok()
            {
                if let Err(error) = state
                    .moderation
                    .record_unban(chat_id.0, target.0 as i64)
                    .await
                {
                    warn!(?error, "手动解封记录保存失败");
                }
                format!("✅ 已解除 {label} 的封禁。")
            } else {
                "解封失败（用户可能未被封禁或机器人权限不足）。".into()
            }
        }
        ModAction::Kick => {
            let ok = bot.ban_chat_member(chat_id, target).await.is_ok()
                && bot
                    .unban_chat_member(chat_id, target)
                    .only_if_banned(true)
                    .await
                    .is_ok();
            if ok {
                format!("👢 已踢出 {label}。")
            } else {
                "踢出失败（可能权限不足）。".into()
            }
        }
        ModAction::Mute => {
            let mut req = bot.restrict_chat_member(chat_id, target, ChatPermissions::empty());
            if let Some(s) = mute_seconds {
                let until = chrono::Utc::now() + chrono::Duration::seconds(s as i64);
                req = req.until_date(until);
            }
            if req.await.is_ok() {
                let dur = mute_seconds
                    .map(|s| format!("{s}s"))
                    .unwrap_or_else(|| "永久".into());
                format!("🔇 已禁言 {label}（{dur}）。")
            } else {
                "禁言失败（可能权限不足）。".into()
            }
        }
        ModAction::Unmute => {
            let perms = bot
                .get_chat(chat_id)
                .await
                .ok()
                .and_then(|chat| chat.permissions())
                .unwrap_or(
                    ChatPermissions::SEND_MESSAGES
                        | ChatPermissions::SEND_MEDIA_MESSAGES
                        | ChatPermissions::SEND_OTHER_MESSAGES
                        | ChatPermissions::SEND_POLLS
                        | ChatPermissions::ADD_WEB_PAGE_PREVIEWS,
                );
            if bot
                .restrict_chat_member(chat_id, target, perms)
                .await
                .is_ok()
            {
                format!("🔊 已解除 {label} 的禁言。")
            } else {
                "解除禁言失败（可能权限不足）。".into()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_durations() {
        assert_eq!(parse_mute_duration(Some("30s")), Some(30));
        assert_eq!(parse_mute_duration(Some("10m")), Some(600));
        assert_eq!(parse_mute_duration(Some("2h")), Some(7200));
        assert_eq!(parse_mute_duration(Some("1d")), Some(86400));
        assert_eq!(parse_mute_duration(Some("5")), Some(300)); // 无单位按分钟
        assert_eq!(parse_mute_duration(Some("")), None);
        assert_eq!(parse_mute_duration(None), None);
        assert_eq!(parse_mute_duration(Some("abc")), None);
    }

    #[test]
    fn command_parsing() {
        assert_eq!(ModAction::from_command("/ban"), Some(ModAction::Ban));
        assert_eq!(
            ModAction::from_command("/mute@bot 10m"),
            Some(ModAction::Mute)
        );
        assert_eq!(ModAction::from_command("/del"), Some(ModAction::Delete));
        assert_eq!(
            ModAction::from_command("/unban 123"),
            Some(ModAction::Unban)
        );
        assert_eq!(ModAction::from_command("/hello"), None);
    }
}
