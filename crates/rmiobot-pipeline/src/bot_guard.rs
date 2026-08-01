//! 群内机器人管控逻辑（对标 gemini `services/group_admin/bot_guard.py`）。
//! Telegram I/O 在 `rmiobot-bin`；此处为纯领域评估。

use rmiobot_config::BotGuardConfig;
use rmiobot_storage::{
    BotGuardRepo, STATUS_CLEARED, STATUS_FAILED, STATUS_LEFT, STATUS_MUTED, STATUS_PENDING,
    STATUS_PROMOTED,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberAdminState {
    NotAdmin,
    Administrator,
    Owner,
    Left,
    RestrictedNoSend,
    Member,
}

#[derive(Debug, Clone)]
pub struct BotGuardEvaluateInput {
    pub global_enabled: bool,
    pub chat_guard_enabled: bool,
    pub is_self_bot: bool,
    pub whitelisted: bool,
    pub pending_status: Option<String>,
    pub member_state: MemberAdminState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotGuardAction {
    None,
    Clear { status: &'static str },
    Mute,
    AlreadyMuted,
}

pub fn grace_seconds(cfg: &BotGuardConfig) -> u64 {
    cfg.grace_sec.max(5)
}

pub fn compute_due_time(now_unix: f64, cfg: &BotGuardConfig) -> f64 {
    now_unix + grace_seconds(cfg) as f64
}

pub fn evaluate_pending(input: &BotGuardEvaluateInput) -> BotGuardAction {
    if input.pending_status.as_deref() != Some(STATUS_PENDING) {
        return BotGuardAction::None;
    }
    if input.is_self_bot {
        return BotGuardAction::Clear {
            status: STATUS_CLEARED,
        };
    }
    if !input.global_enabled || !input.chat_guard_enabled {
        return BotGuardAction::Clear {
            status: STATUS_CLEARED,
        };
    }
    if input.whitelisted {
        return BotGuardAction::Clear {
            status: STATUS_CLEARED,
        };
    }

    match input.member_state {
        MemberAdminState::Administrator | MemberAdminState::Owner => BotGuardAction::Clear {
            status: STATUS_PROMOTED,
        },
        MemberAdminState::Left => BotGuardAction::Clear {
            status: STATUS_LEFT,
        },
        MemberAdminState::RestrictedNoSend => BotGuardAction::AlreadyMuted,
        MemberAdminState::Member => BotGuardAction::Mute,
        MemberAdminState::NotAdmin => BotGuardAction::Mute,
    }
}

pub fn cancel_status_for_admin_promotion() -> &'static str {
    STATUS_PROMOTED
}

pub fn cancel_status_for_leave() -> &'static str {
    STATUS_LEFT
}

pub async fn record_bot_join(
    repo: &BotGuardRepo,
    chat_id: i64,
    bot_id: i64,
    username: &str,
    due_time: f64,
) -> anyhow::Result<()> {
    repo.upsert_pending(chat_id, bot_id, username, due_time)
        .await
}

pub async fn cancel_if_pending(
    repo: &BotGuardRepo,
    chat_id: i64,
    bot_id: i64,
    status: &str,
) -> anyhow::Result<()> {
    if repo.get_status(chat_id, bot_id).await? == Some(STATUS_PENDING.to_string()) {
        repo.set_status(chat_id, bot_id, status).await?;
    }
    Ok(())
}

pub async fn apply_evaluate_result(
    repo: &BotGuardRepo,
    chat_id: i64,
    bot_id: i64,
    action: BotGuardAction,
) -> anyhow::Result<()> {
    match action {
        BotGuardAction::None => {}
        BotGuardAction::Clear { status } => {
            repo.set_status(chat_id, bot_id, status).await?;
        }
        BotGuardAction::AlreadyMuted => {
            repo.set_status(chat_id, bot_id, STATUS_MUTED).await?;
        }
        BotGuardAction::Mute => {
            repo.set_status(chat_id, bot_id, STATUS_MUTED).await?;
        }
    }
    Ok(())
}

pub fn mute_failed_status() -> &'static str {
    STATUS_FAILED
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending_input(member: MemberAdminState) -> BotGuardEvaluateInput {
        BotGuardEvaluateInput {
            global_enabled: true,
            chat_guard_enabled: true,
            is_self_bot: false,
            whitelisted: false,
            pending_status: Some(STATUS_PENDING.to_string()),
            member_state: member,
        }
    }

    #[test]
    fn grace_min_five_seconds() {
        let cfg = BotGuardConfig {
            grace_sec: 1,
            ..BotGuardConfig::default()
        };
        assert_eq!(grace_seconds(&cfg), 5);
    }

    #[test]
    fn evaluate_mute_non_admin_bot() {
        let action = evaluate_pending(&pending_input(MemberAdminState::Member));
        assert_eq!(action, BotGuardAction::Mute);
    }

    #[test]
    fn evaluate_promoted_admin_clears() {
        let action = evaluate_pending(&pending_input(MemberAdminState::Administrator));
        assert_eq!(
            action,
            BotGuardAction::Clear {
                status: STATUS_PROMOTED
            }
        );
    }

    #[test]
    fn evaluate_whitelist_clears() {
        let mut input = pending_input(MemberAdminState::Member);
        input.whitelisted = true;
        assert_eq!(
            evaluate_pending(&input),
            BotGuardAction::Clear {
                status: STATUS_CLEARED
            }
        );
    }

    #[test]
    fn evaluate_disabled_global_clears() {
        let mut input = pending_input(MemberAdminState::Member);
        input.global_enabled = false;
        assert_eq!(
            evaluate_pending(&input),
            BotGuardAction::Clear {
                status: STATUS_CLEARED
            }
        );
    }
}
