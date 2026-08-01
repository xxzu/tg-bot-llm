//! Telegram 内联菜单会话：绑定创建者，并以最后一次授权操作为起点计算空闲超时。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use teloxide::prelude::*;
use teloxide::types::{ChatMemberKind, MessageId, UserId};
use teloxide::{ApiError, RequestError};
use tokio::sync::Mutex;
use tracing::warn;

pub const MENU_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
type MenuKey = (i64, i32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuOwner {
    User(UserId),
    GroupAdministrators,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuTarget {
    pub user_id: UserId,
    pub label: String,
    pub message_id: MessageId,
    pub is_bot: bool,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MenuContext {
    pub is_group: bool,
    pub opener_is_group_admin: bool,
    pub opener_is_owner: bool,
    pub target: Option<MenuTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuTouch {
    Refreshed,
    NotOwner,
    Expired,
}

#[derive(Debug, Clone)]
struct MenuSession {
    owner: MenuOwner,
    generation: u64,
    context: MenuContext,
}

#[derive(Default)]
struct MenuSessionState {
    sessions: HashMap<MenuKey, MenuSession>,
    next_generation: u64,
}

pub struct MenuSessionManager {
    state: Mutex<MenuSessionState>,
    idle_timeout: Duration,
}

impl Default for MenuSessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl MenuSessionManager {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(MenuSessionState::default()),
            idle_timeout: MENU_IDLE_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_timeout(idle_timeout: Duration) -> Self {
        Self {
            state: Mutex::new(MenuSessionState::default()),
            idle_timeout,
        }
    }

    pub async fn register(
        self: &Arc<Self>,
        bot: Bot,
        chat_id: ChatId,
        message_id: MessageId,
        owner: MenuOwner,
        context: MenuContext,
    ) {
        let key = menu_key(chat_id, message_id);
        let generation = {
            let mut state = self.state.lock().await;
            let generation = next_generation(&mut state);
            state.sessions.insert(
                key,
                MenuSession {
                    owner,
                    generation,
                    context,
                },
            );
            generation
        };
        self.spawn_expiry(bot, chat_id, message_id, generation);
    }

    pub async fn touch(
        self: &Arc<Self>,
        bot: Bot,
        chat_id: ChatId,
        message_id: MessageId,
        actor: UserId,
    ) -> Result<MenuTouch, RequestError> {
        let key = menu_key(chat_id, message_id);
        let owner = {
            let mut state = self.state.lock().await;
            let Some(session) = state.sessions.get(&key) else {
                return Ok(MenuTouch::Expired);
            };
            match session.owner {
                MenuOwner::User(owner) if owner == actor => {
                    let generation = refresh_session(&mut state, key);
                    drop(state);
                    self.spawn_expiry(bot, chat_id, message_id, generation);
                    return Ok(MenuTouch::Refreshed);
                }
                MenuOwner::User(_) => return Ok(MenuTouch::NotOwner),
                MenuOwner::GroupAdministrators => MenuOwner::GroupAdministrators,
            }
        };

        debug_assert_eq!(owner, MenuOwner::GroupAdministrators);
        let member = bot.get_chat_member(chat_id, actor).await?;
        if !matches!(
            member.kind,
            ChatMemberKind::Administrator(_) | ChatMemberKind::Owner(_)
        ) {
            return Ok(MenuTouch::NotOwner);
        }

        let generation = {
            let mut state = self.state.lock().await;
            let Some(session) = state.sessions.get(&key) else {
                return Ok(MenuTouch::Expired);
            };
            if session.owner != MenuOwner::GroupAdministrators {
                return Ok(MenuTouch::NotOwner);
            }
            refresh_session(&mut state, key)
        };
        self.spawn_expiry(bot, chat_id, message_id, generation);
        Ok(MenuTouch::Refreshed)
    }

    pub async fn context(&self, chat_id: ChatId, message_id: MessageId) -> Option<MenuContext> {
        self.state
            .lock()
            .await
            .sessions
            .get(&menu_key(chat_id, message_id))
            .map(|session| session.context.clone())
    }

    fn spawn_expiry(
        self: &Arc<Self>,
        bot: Bot,
        chat_id: ChatId,
        message_id: MessageId,
        generation: u64,
    ) {
        let sessions = Arc::clone(self);
        let timeout = self.idle_timeout;
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            let key = menu_key(chat_id, message_id);
            let should_delete = {
                let mut state = sessions.state.lock().await;
                if state.sessions.get(&key).map(|session| session.generation) == Some(generation) {
                    state.sessions.remove(&key);
                    true
                } else {
                    false
                }
            };
            if should_delete {
                match bot.delete_message(chat_id, message_id).await {
                    Ok(_) | Err(RequestError::Api(ApiError::MessageToDeleteNotFound)) => {}
                    Err(error) => {
                        warn!(
                            ?error,
                            chat_id = chat_id.0,
                            message_id = message_id.0,
                            "空闲菜单自动删除失败"
                        );
                    }
                }
            }
        });
    }
}

fn menu_key(chat_id: ChatId, message_id: MessageId) -> MenuKey {
    (chat_id.0, message_id.0)
}

fn next_generation(state: &mut MenuSessionState) -> u64 {
    state.next_generation = state.next_generation.wrapping_add(1).max(1);
    state.next_generation
}

fn refresh_session(state: &mut MenuSessionState, key: MenuKey) -> u64 {
    let generation = next_generation(state);
    if let Some(session) = state.sessions.get_mut(&key) {
        session.generation = generation;
    }
    generation
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn mock_bot(server: &MockServer) -> Bot {
        Bot::new("123456:TEST_TOKEN").set_api_url(server.uri().parse().expect("mock url"))
    }

    #[tokio::test]
    async fn only_owner_can_refresh_user_menu() {
        let manager = Arc::new(MenuSessionManager::with_timeout(Duration::from_secs(60)));
        let server = MockServer::start().await;
        let bot = mock_bot(&server);
        let chat_id = ChatId(-100);
        let message_id = MessageId(9);
        manager
            .register(
                bot.clone(),
                chat_id,
                message_id,
                MenuOwner::User(UserId(7)),
                MenuContext::default(),
            )
            .await;

        assert_eq!(
            manager
                .touch(bot.clone(), chat_id, message_id, UserId(8))
                .await
                .expect("touch"),
            MenuTouch::NotOwner
        );
        assert_eq!(
            manager
                .touch(bot, chat_id, message_id, UserId(7))
                .await
                .expect("touch"),
            MenuTouch::Refreshed
        );
    }

    #[tokio::test]
    async fn concurrent_refreshes_keep_one_monotonic_generation() {
        let manager = Arc::new(MenuSessionManager::with_timeout(Duration::from_secs(60)));
        let server = MockServer::start().await;
        let bot = mock_bot(&server);
        let chat_id = ChatId(7);
        let message_id = MessageId(9);
        let owner = UserId(11);
        manager
            .register(
                bot.clone(),
                chat_id,
                message_id,
                MenuOwner::User(owner),
                MenuContext::default(),
            )
            .await;

        let mut tasks = Vec::new();
        for _ in 0..32 {
            let manager = Arc::clone(&manager);
            let bot = bot.clone();
            tasks.push(tokio::spawn(async move {
                manager
                    .touch(bot, chat_id, message_id, owner)
                    .await
                    .expect("touch")
            }));
        }
        for task in tasks {
            assert_eq!(task.await.expect("join"), MenuTouch::Refreshed);
        }

        let state = manager.state.lock().await;
        assert_eq!(state.sessions.len(), 1);
        assert_eq!(
            state.sessions[&menu_key(chat_id, message_id)].generation,
            state.next_generation
        );
    }

    #[tokio::test]
    async fn anonymous_admin_menu_accepts_verified_group_admin() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/bot123456:TEST_TOKEN/GetChatMember"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "result": {
                    "user": {
                        "id": 11,
                        "is_bot": false,
                        "first_name": "Admin"
                    },
                    "status": "administrator",
                    "is_anonymous": false,
                    "can_be_edited": false,
                    "can_manage_chat": true,
                    "can_change_info": true,
                    "can_delete_messages": true,
                    "can_manage_video_chats": true,
                    "can_invite_users": true,
                    "can_restrict_members": true,
                    "can_pin_messages": true,
                    "can_promote_members": true
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let manager = Arc::new(MenuSessionManager::with_timeout(Duration::from_secs(60)));
        let bot = mock_bot(&server);
        let chat_id = ChatId(-100);
        let message_id = MessageId(9);
        manager
            .register(
                bot.clone(),
                chat_id,
                message_id,
                MenuOwner::GroupAdministrators,
                MenuContext::default(),
            )
            .await;

        assert_eq!(
            manager
                .touch(bot, chat_id, message_id, UserId(11))
                .await
                .expect("touch"),
            MenuTouch::Refreshed
        );
    }

    #[tokio::test]
    async fn last_touch_restarts_full_idle_timeout_before_delete() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/bot123456:TEST_TOKEN/DeleteMessage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "result": true
            })))
            .expect(1)
            .mount(&server)
            .await;

        let timeout = Duration::from_millis(80);
        let manager = Arc::new(MenuSessionManager::with_timeout(timeout));
        let bot = mock_bot(&server);
        let chat_id = ChatId(7);
        let message_id = MessageId(9);
        let owner = UserId(11);
        manager
            .register(
                bot.clone(),
                chat_id,
                message_id,
                MenuOwner::User(owner),
                MenuContext::default(),
            )
            .await;

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            manager
                .touch(bot, chat_id, message_id, owner)
                .await
                .expect("touch"),
            MenuTouch::Refreshed
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            server
                .received_requests()
                .await
                .expect("requests")
                .is_empty(),
            "旧计时不得提前删除菜单"
        );

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(server.received_requests().await.expect("requests").len(), 1);
    }
}
