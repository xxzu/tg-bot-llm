use crate::state::AppState;
use rmiobot_pipeline::bot_guard::{
    apply_evaluate_result, cancel_if_pending, cancel_status_for_admin_promotion,
    cancel_status_for_leave, compute_due_time, evaluate_pending, grace_seconds, mute_failed_status,
    record_bot_join, BotGuardAction, BotGuardEvaluateInput, MemberAdminState,
};
use std::time::{SystemTime, UNIX_EPOCH};
use teloxide::prelude::*;
use teloxide::types::{ChatMemberKind, ChatMemberUpdated, ChatPermissions};
use tracing::{info, warn};

pub async fn handle_chat_member_update(
    bot: Bot,
    update: ChatMemberUpdated,
    state: AppState,
) -> ResponseResult<()> {
    let chat = &update.chat;
    if !chat.is_group() && !chat.is_supergroup() {
        return Ok(());
    }

    let user = &update.new_chat_member.user;
    if !user.is_bot {
        return Ok(());
    }

    let me = bot.get_me().await?;
    if user.id == me.id {
        return Ok(());
    }

    let chat_id = chat.id.0;
    let bot_id = user.id.0 as i64;
    let repo = &state.bot_guard;

    let old = &update.old_chat_member;
    let new = &update.new_chat_member;

    if new.kind.is_administrator() || new.kind.is_owner() {
        cancel_if_pending(repo, chat_id, bot_id, cancel_status_for_admin_promotion())
            .await
            .ok();
        return Ok(());
    }

    if new.kind.is_left() || new.kind.is_banned() {
        cancel_if_pending(repo, chat_id, bot_id, cancel_status_for_leave())
            .await
            .ok();
        return Ok(());
    }

    let joined = old.kind.is_left() && new.kind.is_present();
    if !joined {
        return Ok(());
    }

    if !state.config.bot_guard.enabled {
        return Ok(());
    }

    let group = state
        .groups
        .get(chat_id)
        .await
        .unwrap_or_else(|_| rmiobot_storage::GroupSettings::defaults(chat_id));
    if !group.bot_guard_enabled {
        return Ok(());
    }

    let username = user
        .username
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| user.first_name.clone());

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let due = compute_due_time(now, &state.config.bot_guard);
    if let Err(e) = record_bot_join(repo, chat_id, bot_id, &username, due).await {
        warn!(?e, chat_id, bot_id, "bot_guard record_join failed");
        return Ok(());
    }

    let grace = grace_seconds(&state.config.bot_guard);
    let repo = repo.clone();
    let bot = bot.clone();
    let enforce = EnforceCtx {
        chat_id,
        bot_id,
        self_bot_id: me.id.0 as i64,
        global_on: state.config.bot_guard.enabled,
        chat_on: group.bot_guard_enabled,
    };

    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(grace)).await;
        if let Err(e) = evaluate_and_enforce(&bot, &repo, &enforce).await {
            warn!(?e, chat_id, bot_id, "bot_guard enforce failed");
        }
    });

    Ok(())
}

/// 执法上下文（聚合 chat/bot id 与开关标志）。
#[derive(Debug, Clone, Copy)]
struct EnforceCtx {
    chat_id: i64,
    bot_id: i64,
    self_bot_id: i64,
    global_on: bool,
    chat_on: bool,
}

async fn evaluate_and_enforce(
    bot: &Bot,
    repo: &rmiobot_storage::BotGuardRepo,
    ctx: &EnforceCtx,
) -> anyhow::Result<()> {
    let EnforceCtx {
        chat_id,
        bot_id,
        self_bot_id,
        global_on,
        chat_on,
    } = *ctx;
    let member = bot
        .get_chat_member(ChatId(chat_id), UserId(bot_id as u64))
        .await?;
    let state = map_member_state(&member.kind);
    let pending = repo.get_status(chat_id, bot_id).await?;
    let whitelisted = repo.is_whitelisted(chat_id, bot_id).await;

    let input = BotGuardEvaluateInput {
        global_enabled: global_on,
        chat_guard_enabled: chat_on,
        is_self_bot: bot_id == self_bot_id,
        whitelisted,
        pending_status: pending,
        member_state: state,
    };

    let action = evaluate_pending(&input);
    match action {
        BotGuardAction::Mute => {
            let perms = ChatPermissions::empty();
            if bot
                .restrict_chat_member(ChatId(chat_id), UserId(bot_id as u64), perms)
                .await
                .is_ok()
            {
                apply_evaluate_result(repo, chat_id, bot_id, action).await?;
                info!(chat_id, bot_id, "bot_guard muted new bot");
            } else {
                repo.set_status(chat_id, bot_id, mute_failed_status())
                    .await?;
            }
        }
        other => {
            apply_evaluate_result(repo, chat_id, bot_id, other).await?;
        }
    }
    Ok(())
}

/// 汇总本群机器人列表文本：合并白名单与追踪过的入群记录。
/// 不调用 Telegram API（Telegram 不提供「列出全部成员」接口），便于单测。
pub async fn format_listbots(state: &AppState, chat_id: i64) -> String {
    let whitelist = state.bot_guard.list_whitelist(chat_id).await;
    let pending = state
        .bot_guard
        .list_pending_rows(chat_id)
        .await
        .unwrap_or_default();
    render_listbots(&whitelist, &pending)
}

fn render_listbots(
    whitelist: &std::collections::HashMap<i64, String>,
    pending: &[rmiobot_storage::BotGuardPendingRow],
) -> String {
    use std::collections::BTreeMap;
    let mut entries: BTreeMap<i64, (String, Vec<String>)> = BTreeMap::new();
    for (bid, name) in whitelist {
        entries
            .entry(*bid)
            .or_insert_with(|| (name.clone(), Vec::new()))
            .1
            .push("✅ 白名单".to_string());
    }
    for row in pending {
        let entry = entries
            .entry(row.bot_id)
            .or_insert_with(|| (row.username.clone(), Vec::new()));
        entry.1.push(format!("状态:{}", row.status));
    }

    if entries.is_empty() {
        return "📭 暂未发现本群机器人（仅记录见过入群的机器人与白名单）。".to_string();
    }

    let mut lines = vec![format!("🤖 本群机器人（{}）", entries.len())];
    for (bid, (name, flags)) in entries {
        let label = if name.is_empty() {
            bid.to_string()
        } else {
            name
        };
        lines.push(format!("• {label}（{bid}）：{}", flags.join(" / ")));
    }
    lines.push("白名单：回复机器人消息后 /allowbot，或 /allowbot <bot_id>".to_string());
    lines.join("\n")
}

fn map_member_state(kind: &ChatMemberKind) -> MemberAdminState {
    if kind.is_owner() {
        MemberAdminState::Owner
    } else if kind.is_administrator() {
        MemberAdminState::Administrator
    } else if kind.is_left() || kind.is_banned() {
        MemberAdminState::Left
    } else if kind.is_restricted() {
        MemberAdminState::RestrictedNoSend
    } else if kind.is_member() {
        MemberAdminState::Member
    } else {
        MemberAdminState::NotAdmin
    }
}

pub async fn rearm_pending_on_startup(
    bot: Bot,
    repo: rmiobot_storage::BotGuardRepo,
    cfg: rmiobot_config::BotGuardConfig,
) -> anyhow::Result<()> {
    if !cfg.enabled {
        return Ok(());
    }
    let me = bot.get_me().await?;
    let self_id = me.id.0 as i64;
    let rows = repo.list_pending_for_rearm().await?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);

    for (chat_id, bot_id, due_time) in rows {
        let delay = (due_time - now).max(0.0) as u64;
        let bot = bot.clone();
        let repo = repo.clone();
        let enforce = EnforceCtx {
            chat_id,
            bot_id,
            self_bot_id: self_id,
            global_on: true,
            chat_on: true,
        };
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(delay.max(1))).await;
            let _ = evaluate_and_enforce(&bot, &repo, &enforce).await;
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::render_listbots;
    use rmiobot_storage::{BotGuardPendingRow, STATUS_PENDING};
    use std::collections::HashMap;

    #[test]
    fn render_empty_lists() {
        let out = render_listbots(&HashMap::new(), &[]);
        assert!(out.contains("暂未发现"));
    }

    #[test]
    fn render_merges_whitelist_and_pending() {
        let mut wl = HashMap::new();
        wl.insert(7i64, "wlbot".to_string());
        let pending = vec![BotGuardPendingRow {
            bot_id: 9,
            username: "adbot".into(),
            join_time: "2026-01-01".into(),
            status: STATUS_PENDING.into(),
        }];
        let out = render_listbots(&wl, &pending);
        assert!(out.contains("wlbot"));
        assert!(out.contains("✅ 白名单"));
        assert!(out.contains("adbot"));
        assert!(out.contains("本群机器人（2）"));
    }
}
