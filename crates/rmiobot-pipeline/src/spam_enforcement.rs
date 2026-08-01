//! Spam 执法策略层（纯逻辑，teloxide 处置在 bin 层）。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalateAction {
    Kick,
    Ban,
}

impl EscalateAction {
    pub fn parse(s: &str) -> Self {
        if s.eq_ignore_ascii_case("ban") {
            Self::Ban
        } else {
            Self::Kick
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpamEnforcementDecision {
    pub warn_count: u32,
    pub threshold: u32,
    pub should_escalate: bool,
    pub escalate_action: EscalateAction,
    pub is_tg_admin: bool,
    pub notice: String,
}

pub fn decide_spam_enforcement(
    warn_count: u32,
    ban_threshold: u32,
    escalate_action: &str,
    mention: &str,
    is_tg_admin: bool,
) -> SpamEnforcementDecision {
    let threshold = ban_threshold.max(1);
    let action = EscalateAction::parse(escalate_action);
    let should_escalate = warn_count >= threshold;

    let action_word = match action {
        EscalateAction::Ban => "封禁",
        EscalateAction::Kick => "踢出",
    };

    let notice = if should_escalate {
        if is_tg_admin {
            format!(
                "🚫 {mention} 触发广告规则，累计警告 {warn_count} 次（满 {threshold} 次）。\
                （发送者为群管理员，仍会删帖；满额后可能无法{action_word}该管理员。）"
            )
        } else {
            format!(
                "🚫 {mention} 触发广告规则，累计警告 {warn_count} 次（满 {threshold} 次），\
                将{action_word}。本条广告即将删除。"
            )
        }
    } else {
        let remaining = threshold - warn_count;
        format!(
            "⚠️ {mention} 触发广告规则，第 {warn_count}/{threshold} 次警告，\
            再犯 {remaining} 次将{action_word}。本条广告即将删除。"
        )
    };

    SpamEnforcementDecision {
        warn_count,
        threshold,
        should_escalate,
        escalate_action: action,
        is_tg_admin,
        notice,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn below_threshold_warn_only() {
        let d = decide_spam_enforcement(1, 3, "kick", "@user", false);
        assert!(!d.should_escalate);
        assert!(d.notice.contains("1/3"));
    }

    #[test]
    fn at_threshold_escalates() {
        let d = decide_spam_enforcement(3, 3, "kick", "@user", false);
        assert!(d.should_escalate);
        assert_eq!(d.escalate_action, EscalateAction::Kick);
    }

    #[test]
    fn ban_action_text() {
        let d = decide_spam_enforcement(3, 3, "ban", "@user", false);
        assert_eq!(d.escalate_action, EscalateAction::Ban);
        assert!(d.notice.contains("封禁"));
    }
}
