//! 群内 Bot 对话固定额度状态机。
//!
//! 设计约束：每个 `(chat_id, bot_id)` 会话最多成功回复 10 轮；活跃期间的显式
//! 唤醒不会重置额度；耗尽后只有新的非回复显式消息才能开启下一段会话。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use rmiobot_core::IncomingChatContext;

use crate::trigger::is_explicit_wake;

pub const BOT_CONVERSATION_MAX_TURNS: u8 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionState {
    Active { completed: u8, reserved: u8 },
    Exhausted,
}

#[derive(Debug, Default)]
pub struct BotConversationStore {
    sessions: Mutex<HashMap<(i64, i64), SessionState>>,
}

impl BotConversationStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_sessions(&self) -> MutexGuard<'_, HashMap<(i64, i64), SessionState>> {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// 尝试为一条群内 Bot 消息预占轮次。
    ///
    /// 空闲状态要求显式唤醒；活跃状态允许自然续聊；耗尽状态只接受不属于旧回复链的
    /// 新显式消息。许可未提交便被丢弃时会自动归还预占额度。
    pub fn try_admit(self: &Arc<Self>, ctx: &IncomingChatContext) -> Option<BotConversationTurn> {
        if !ctx.chat_type.is_group_like() {
            return None;
        }

        let key = (ctx.chat_id, ctx.user_id);
        let explicit = is_explicit_wake(ctx);
        let fresh_explicit = explicit && ctx.reply_to_message_id.is_none();
        let force_follow_up;

        {
            let mut sessions = self.lock_sessions();
            match sessions.get_mut(&key) {
                None if explicit => {
                    sessions.insert(
                        key,
                        SessionState::Active {
                            completed: 0,
                            reserved: 1,
                        },
                    );
                    force_follow_up = false;
                }
                None => return None,
                Some(SessionState::Active {
                    completed,
                    reserved,
                }) if completed.saturating_add(*reserved) < BOT_CONVERSATION_MAX_TURNS => {
                    *reserved += 1;
                    force_follow_up = !explicit;
                }
                Some(SessionState::Active { .. }) => return None,
                Some(state @ SessionState::Exhausted) if fresh_explicit => {
                    *state = SessionState::Active {
                        completed: 0,
                        reserved: 1,
                    };
                    force_follow_up = false;
                }
                Some(SessionState::Exhausted) => return None,
            }
        }

        Some(BotConversationTurn {
            store: Arc::clone(self),
            key,
            force_follow_up,
            finished: false,
        })
    }

    pub fn clear_chat(&self, chat_id: i64) {
        self.lock_sessions()
            .retain(|(session_chat_id, _), _| *session_chat_id != chat_id);
    }

    fn finish_turn(&self, key: (i64, i64), completed_successfully: bool) {
        let mut sessions = self.lock_sessions();
        let Some(SessionState::Active {
            completed,
            reserved,
        }) = sessions.get_mut(&key)
        else {
            return;
        };

        *reserved = reserved.saturating_sub(1);
        if completed_successfully {
            *completed = completed.saturating_add(1);
        }
        if *completed >= BOT_CONVERSATION_MAX_TURNS {
            sessions.insert(key, SessionState::Exhausted);
        }
    }
}

/// 一条已获准处理的 Bot 消息。只有成功回复后才提交并消耗一轮。
pub struct BotConversationTurn {
    store: Arc<BotConversationStore>,
    key: (i64, i64),
    force_follow_up: bool,
    finished: bool,
}

impl BotConversationTurn {
    pub fn force_follow_up(&self) -> bool {
        self.force_follow_up
    }

    pub fn complete(mut self) {
        self.store.finish_turn(self.key, true);
        self.finished = true;
    }
}

impl Drop for BotConversationTurn {
    fn drop(&mut self) {
        if !self.finished {
            self.store.finish_turn(self.key, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmiobot_core::{ChatType, TriggerKind};

    fn context(bot_id: i64, text: &str, reply: bool, explicit: bool) -> IncomingChatContext {
        IncomingChatContext {
            user_id: bot_id,
            sender_name: None,
            sender_username: None,
            chat_id: -100,
            chat_type: ChatType::Supergroup,
            trusted_chat: None,
            message_id: 1,
            message_text: text.into(),
            reply_to_message_id: reply.then_some(9),
            reply_to_user_id: None,
            reply_to_sender_name: None,
            reply_to_message_text: None,
            operator_is_anonymous_admin: false,
            has_voice: false,
            is_reply_to_bot: reply,
            is_mention: explicit,
            has_wake_word: explicit,
            has_nickname_wake: false,
            is_follow_up: false,
            trigger_kind: TriggerKind::None,
        }
    }

    #[test]
    fn idle_requires_explicit_trigger() {
        let store = Arc::new(BotConversationStore::new());
        assert!(store.try_admit(&context(1, "路过", false, false)).is_none());
        assert!(store
            .try_admit(&context(1, "喵喵在吗", false, true))
            .is_some());
    }

    #[test]
    fn active_conversation_allows_natural_follow_up() {
        let store = Arc::new(BotConversationStore::new());
        store
            .try_admit(&context(1, "喵喵在吗", false, true))
            .expect("initial turn")
            .complete();
        let turn = store
            .try_admit(&context(1, "继续说", false, false))
            .expect("active follow-up");
        assert!(turn.force_follow_up());
    }

    #[test]
    fn ten_completed_turns_exhaust_session_without_sliding_reset() {
        let store = Arc::new(BotConversationStore::new());
        for index in 0..BOT_CONVERSATION_MAX_TURNS {
            let explicit = index == 0 || index == 5;
            store
                .try_admit(&context(1, "喵", false, explicit))
                .expect("turn should fit fixed quota")
                .complete();
        }
        assert!(store.try_admit(&context(1, "继续", true, false)).is_none());
    }

    #[test]
    fn exhausted_session_only_reopens_on_fresh_explicit_message() {
        let store = Arc::new(BotConversationStore::new());
        for index in 0..BOT_CONVERSATION_MAX_TURNS {
            store
                .try_admit(&context(1, "喵", index > 0, index == 0))
                .expect("turn")
                .complete();
        }

        assert!(store.try_admit(&context(1, "喵", true, true)).is_none());
        assert!(store.try_admit(&context(1, "喵", false, true)).is_some());
    }

    #[test]
    fn dropped_turn_does_not_consume_quota() {
        let store = Arc::new(BotConversationStore::new());
        drop(
            store
                .try_admit(&context(1, "喵", false, true))
                .expect("turn"),
        );
        for _ in 0..BOT_CONVERSATION_MAX_TURNS {
            store
                .try_admit(&context(1, "继续", true, false))
                .expect("failed attempt must not consume quota")
                .complete();
        }
    }

    #[test]
    fn sessions_are_isolated_by_peer_bot() {
        let store = Arc::new(BotConversationStore::new());
        for index in 0..BOT_CONVERSATION_MAX_TURNS {
            store
                .try_admit(&context(1, "喵", index > 0, index == 0))
                .expect("first bot turn")
                .complete();
        }
        assert!(store.try_admit(&context(1, "继续", true, false)).is_none());
        assert!(store.try_admit(&context(2, "喵", false, true)).is_some());
    }

    #[test]
    fn concurrent_reservations_cannot_exceed_ten_turns() {
        let store = Arc::new(BotConversationStore::new());
        let mut turns = vec![store
            .try_admit(&context(1, "喵", false, true))
            .expect("initial turn")];
        for _ in 1..BOT_CONVERSATION_MAX_TURNS {
            turns.push(
                store
                    .try_admit(&context(1, "继续", false, false))
                    .expect("reservation within quota"),
            );
        }
        assert!(store
            .try_admit(&context(1, "超额消息", false, false))
            .is_none());
        for turn in turns {
            turn.complete();
        }
        assert!(store
            .try_admit(&context(1, "旧会话继续", true, false))
            .is_none());
    }
}
