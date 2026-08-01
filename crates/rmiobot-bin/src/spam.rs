use crate::state::AppState;
use rmiobot_pipeline::{decide_spam_enforcement, EscalateAction};
use teloxide::prelude::*;
use teloxide::types::{ChatMemberKind, ParseMode};
use tracing::{info, warn};

pub async fn handle_bayes_spam(
    bot: &Bot,
    msg: &Message,
    state: &AppState,
    p_spam: f64,
) -> ResponseResult<()> {
    let chat_id = msg.chat.id.0;
    let message_text = msg.text().or_else(|| msg.caption()).unwrap_or("").trim();

    if let Some(sender) = msg.from.as_ref() {
        if sender.is_bot && !state.config.bayes_spam.moderate_other_bot_messages {
            return Ok(());
        }
        if sender.is_bot {
            let _ = bot.delete_message(msg.chat.id, msg.id).await;
            let _ = state
                .bayes
                .record_spam(
                    chat_id,
                    Some(msg.id.0),
                    Some(sender.id.0 as i64),
                    sender.username.as_deref().unwrap_or(""),
                    message_text,
                    p_spam,
                    rmiobot_storage::SPAM_LABEL_SPAM,
                    "auto",
                    "delete_bot_message",
                )
                .await;
            let _ = state
                .moderation
                .record_violation(
                    chat_id,
                    sender.id.0 as i64,
                    sender.username.as_deref().unwrap_or(""),
                    message_text,
                    "spam",
                    "delete_bot_message",
                )
                .await;
            let _ = bot
                .send_message(
                    msg.chat.id,
                    format!("🤖 已删除机器人发送的广告内容。（p={p_spam:.2}）"),
                )
                .await;
            return Ok(());
        }
    }

    let Some(user) = msg.from.as_ref() else {
        return Ok(());
    };
    let user_id = user.id.0 as i64;
    let mention = user
        .username
        .as_ref()
        .map(|u| format!("@{u}"))
        .unwrap_or_else(|| user.full_name());

    let is_admin = is_chat_admin(bot, msg.chat.id, user.id).await;

    let warn_count = state
        .warnings
        .increment_warning(chat_id, user_id)
        .await
        .unwrap_or_else(|e| {
            warn!(?e, chat_id, user_id, "警告计数失败");
            1
        });

    let decision = decide_spam_enforcement(
        warn_count,
        state.config.bayes_spam.ban_threshold,
        &state.config.bayes_spam.escalate_action,
        &mention,
        is_admin,
    );

    let _ = bot
        .send_message(msg.chat.id, &decision.notice)
        .parse_mode(ParseMode::Html)
        .await;

    if decision.should_escalate && !is_admin {
        let reason = format!("累计广告警告 {warn_count} 次");
        match decision.escalate_action {
            EscalateAction::Ban => {
                let ok = ban_user(bot, msg.chat.id, user.id).await;
                if !ok {
                    warn!(chat_id, user_id, "封禁失败");
                } else if let Err(error) = state
                    .moderation
                    .record_ban(
                        chat_id,
                        user_id,
                        user.username.as_deref().unwrap_or(""),
                        &reason,
                        0,
                        "spam_auto",
                    )
                    .await
                {
                    warn!(?error, chat_id, user_id, "自动封禁记录保存失败");
                }
            }
            EscalateAction::Kick => {
                let ok = kick_user(bot, msg.chat.id, user.id).await;
                if !ok {
                    warn!(chat_id, user_id, "踢出失败");
                }
            }
        }
        let _ = state
            .moderation
            .record_violation(
                chat_id,
                user_id,
                user.username.as_deref().unwrap_or(""),
                message_text,
                "spam",
                &format!("escalate:{reason}"),
            )
            .await;
    } else {
        let _ = state
            .moderation
            .record_violation(
                chat_id,
                user_id,
                user.username.as_deref().unwrap_or(""),
                message_text,
                "spam",
                "warn",
            )
            .await;
    }

    let deleted = bot.delete_message(msg.chat.id, msg.id).await.is_ok();
    let action_taken = if decision.should_escalate && !is_admin {
        match decision.escalate_action {
            EscalateAction::Ban => "delete_and_ban",
            EscalateAction::Kick => "delete_and_kick",
        }
    } else {
        "delete_and_warn"
    };
    if let Err(error) = state
        .bayes
        .record_spam(
            chat_id,
            Some(msg.id.0),
            Some(user_id),
            user.username.as_deref().unwrap_or(""),
            message_text,
            p_spam,
            rmiobot_storage::SPAM_LABEL_SPAM,
            "auto",
            action_taken,
        )
        .await
    {
        warn!(?error, chat_id, user_id, "广告记录保存失败");
    }
    info!(
        chat_id,
        user_id, p_spam, warn_count, deleted, "bayes spam enforced"
    );

    Ok(())
}

async fn is_chat_admin(bot: &Bot, chat_id: ChatId, user_id: UserId) -> bool {
    bot.get_chat_member(chat_id, user_id)
        .await
        .map(|m| {
            matches!(
                m.kind,
                ChatMemberKind::Administrator(_) | ChatMemberKind::Owner(_)
            )
        })
        .unwrap_or(false)
}

async fn kick_user(bot: &Bot, chat_id: ChatId, user_id: UserId) -> bool {
    bot.ban_chat_member(chat_id, user_id).await.is_ok()
        && bot
            .unban_chat_member(chat_id, user_id)
            .only_if_banned(true)
            .await
            .is_ok()
}

async fn ban_user(bot: &Bot, chat_id: ChatId, user_id: UserId) -> bool {
    bot.ban_chat_member(chat_id, user_id).await.is_ok()
}
