use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rmiobot_config::PerformanceConfig;
use rmiobot_core::BotLastReply;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUpRejectionReason {
    NoPreviousReply,
    WindowExpired,
    DifferentUser,
    MessageGapTooLarge,
    MaxTurnsReached,
}

#[derive(Debug, Default)]
pub struct FollowUpStore {
    inner: Mutex<FollowUpInner>,
}

#[derive(Debug, Default)]
struct FollowUpInner {
    last_by_chat: HashMap<i64, BotLastReply>,
    user_turns: HashMap<(i64, i64), u32>,
}

impl FollowUpStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&self) {
        let mut guard = self.lock_inner();
        guard.last_by_chat.clear();
        guard.user_turns.clear();
    }

    fn lock_inner(&self) -> MutexGuard<'_, FollowUpInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn now_unix() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    pub fn record_bot_reply(
        &self,
        chat_id: i64,
        user_id: i64,
        text: &str,
        message_id: i32,
        original_user_message: &str,
    ) {
        let mut guard = self.lock_inner();
        guard.last_by_chat.insert(
            chat_id,
            BotLastReply {
                chat_id,
                message_id,
                reply_to_user_id: user_id,
                original_user_message: original_user_message.to_string(),
                reply_text: text.to_string(),
                full_output: text.to_string(),
                timestamp: Self::now_unix(),
            },
        );
    }

    pub fn record_bot_reply_with_timestamp(
        &self,
        chat_id: i64,
        user_id: i64,
        text: &str,
        message_id: i32,
        timestamp: i64,
    ) {
        let mut guard = self.lock_inner();
        guard.last_by_chat.insert(
            chat_id,
            BotLastReply {
                chat_id,
                message_id,
                reply_to_user_id: user_id,
                original_user_message: String::new(),
                reply_text: text.to_string(),
                full_output: text.to_string(),
                timestamp,
            },
        );
    }

    pub fn get_chat_last_reply(&self, chat_id: i64) -> Option<BotLastReply> {
        self.lock_inner().last_by_chat.get(&chat_id).cloned()
    }

    pub fn get_last_bot_reply_text(&self, chat_id: i64) -> String {
        self.get_chat_last_reply(chat_id)
            .map(|r| r.full_output)
            .unwrap_or_default()
    }

    pub fn mark_explicit_trigger(&self, chat_id: i64, user_id: i64) {
        let mut guard = self.lock_inner();
        guard.user_turns.insert((chat_id, user_id), 0);
        if let Some(last) = guard.last_by_chat.get_mut(&chat_id) {
            last.timestamp = Self::now_unix();
        }
    }

    pub fn mark_follow_up_turn(&self, chat_id: i64, user_id: i64) {
        let mut guard = self.lock_inner();
        if !guard.last_by_chat.contains_key(&chat_id) {
            return;
        }
        let key = (chat_id, user_id);
        let turns = guard.user_turns.entry(key).or_insert(0);
        *turns += 1;
    }

    pub fn is_follow_up_eligible(
        &self,
        chat_id: i64,
        user_id: i64,
        message_id: i32,
        perf: &PerformanceConfig,
        now_unix: i64,
    ) -> bool {
        self.follow_up_rejection_reason(chat_id, user_id, message_id, perf, now_unix)
            .is_none()
    }

    pub fn follow_up_rejection_reason(
        &self,
        chat_id: i64,
        user_id: i64,
        message_id: i32,
        perf: &PerformanceConfig,
        now_unix: i64,
    ) -> Option<FollowUpRejectionReason> {
        let guard = self.lock_inner();
        let Some(last) = guard.last_by_chat.get(&chat_id) else {
            return Some(FollowUpRejectionReason::NoPreviousReply);
        };

        if now_unix - last.timestamp > perf.follow_up_window_sec as i64 {
            return Some(FollowUpRejectionReason::WindowExpired);
        }

        if !perf.follow_up_cross_user && last.reply_to_user_id != user_id {
            return Some(FollowUpRejectionReason::DifferentUser);
        }

        if perf.follow_up_message_id_max_gap > 0 {
            let gap = message_id - last.message_id;
            if gap > perf.follow_up_message_id_max_gap as i32 {
                return Some(FollowUpRejectionReason::MessageGapTooLarge);
            }
        }

        let turns = guard
            .user_turns
            .get(&(chat_id, user_id))
            .copied()
            .unwrap_or(0);
        if turns >= perf.follow_up_max_user_turns {
            return Some(FollowUpRejectionReason::MaxTurnsReached);
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn perf() -> PerformanceConfig {
        PerformanceConfig::default()
    }

    #[test]
    fn follow_up_within_window_same_user() {
        let store = FollowUpStore::new();
        let now = FollowUpStore::now_unix();
        store.record_bot_reply_with_timestamp(200, 10, "bot said hi", 100, now);
        store.mark_explicit_trigger(200, 10);
        store.mark_follow_up_turn(200, 10);

        assert_eq!(store.get_last_bot_reply_text(200), "bot said hi");
        assert!(store.is_follow_up_eligible(200, 10, 101, &perf(), now));
    }

    #[test]
    fn follow_up_wrong_user_when_cross_user_disabled() {
        let store = FollowUpStore::new();
        let now = FollowUpStore::now_unix();
        store.record_bot_reply_with_timestamp(200, 10, "bot said hi", 100, now);

        assert!(!store.is_follow_up_eligible(200, 99, 101, &perf(), now));
    }

    #[test]
    fn follow_up_expired_window() {
        let store = FollowUpStore::new();
        let now = FollowUpStore::now_unix();
        let old = now - 400;
        store.record_bot_reply_with_timestamp(200, 10, "old reply", 100, old);

        assert!(!store.is_follow_up_eligible(200, 10, 101, &perf(), now));
    }

    #[test]
    fn follow_up_message_id_gap_too_large() {
        let store = FollowUpStore::new();
        let now = FollowUpStore::now_unix();
        store.record_bot_reply_with_timestamp(200, 10, "reply", 100, now);

        let mut performance = perf();
        performance.follow_up_message_id_max_gap = 3;
        assert!(!store.is_follow_up_eligible(200, 10, 105, &performance, now));
        assert!(store.is_follow_up_eligible(200, 10, 103, &performance, now));
    }

    #[test]
    fn follow_up_message_id_gap_is_disabled_by_default() {
        let store = FollowUpStore::new();
        let now = FollowUpStore::now_unix();
        store.record_bot_reply_with_timestamp(200, 10, "reply", 100, now);

        assert!(store.is_follow_up_eligible(200, 10, 500, &perf(), now));
    }

    #[test]
    fn follow_up_max_turns_exceeded() {
        let store = FollowUpStore::new();
        let now = FollowUpStore::now_unix();
        store.record_bot_reply_with_timestamp(200, 10, "reply", 100, now);
        store.mark_follow_up_turn(200, 10);
        store.mark_follow_up_turn(200, 10);
        store.mark_follow_up_turn(200, 10);

        assert!(!store.is_follow_up_eligible(200, 10, 101, &perf(), now));
    }
}
