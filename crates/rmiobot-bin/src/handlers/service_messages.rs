use crate::state::AppState;
use teloxide::prelude::*;
use teloxide::types::MessageKind;
use tracing::debug;

pub fn is_deletable_service(message: &Message) -> bool {
    matches!(
        message.kind,
        MessageKind::NewChatMembers(_)
            | MessageKind::LeftChatMember(_)
            | MessageKind::Pinned(_)
            | MessageKind::ForumTopicCreated(_)
            | MessageKind::ForumTopicClosed(_)
            | MessageKind::ForumTopicReopened(_)
            | MessageKind::GeneralForumTopicHidden(_)
            | MessageKind::GeneralForumTopicUnhidden(_)
            | MessageKind::VideoChatStarted(_)
            | MessageKind::VideoChatEnded(_)
            | MessageKind::VideoChatParticipantsInvited(_)
    )
}

pub async fn handle_service_message(
    bot: Bot,
    message: Message,
    state: AppState,
) -> ResponseResult<()> {
    if message.chat.is_private() || !is_deletable_service(&message) {
        return Ok(());
    }
    let enabled = state
        .groups
        .get(message.chat.id.0)
        .await
        .map(|settings| settings.delete_service_messages_enabled)
        .unwrap_or(false);
    if enabled {
        if let Err(error) = bot.delete_message(message.chat.id, message.id).await {
            debug!(?error, chat_id = message.chat.id.0, "删除服务消息失败");
        }
    }
    Ok(())
}
