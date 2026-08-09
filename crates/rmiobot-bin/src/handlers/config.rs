use crate::menu_session::{MenuContext, MenuOwner, MenuTouch};
use crate::state::AppState;
use rmiobot_storage::GroupSettings;
use teloxide::payloads::EditMessageTextSetters;
use teloxide::prelude::*;
use teloxide::types::{InlineKeyboardButton, InlineKeyboardMarkup, MessageId};
use teloxide::{ApiError, RequestError};
use tracing::warn;

pub async fn send_config_panel(
    bot: &Bot,
    chat_id: ChatId,
    db_chat_id: i64,
    owner: MenuOwner,
    context: MenuContext,
    state: &AppState,
) -> ResponseResult<()> {
    let (text, keyboard) = config_panel(db_chat_id, state).await;
    let message = bot
        .send_message(chat_id, text)
        .reply_markup(keyboard)
        .await?;
    state
        .menu_sessions
        .register(bot.clone(), chat_id, message.id, owner, context)
        .await;
    Ok(())
}

pub fn is_config_callback(query: &CallbackQuery) -> bool {
    is_config_data(query.data.as_deref())
}

fn is_config_data(data: Option<&str>) -> bool {
    data.is_some_and(|data| data.starts_with("cfg:"))
}

pub async fn edit_config_panel(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    db_chat_id: i64,
    state: &AppState,
) -> ResponseResult<()> {
    let (text, keyboard) = config_panel(db_chat_id, state).await;
    match bot
        .edit_message_text(chat_id, message_id, text)
        .reply_markup(keyboard)
        .await
    {
        Ok(_) | Err(RequestError::Api(ApiError::MessageNotModified)) => Ok(()),
        Err(error) => Err(error),
    }
}

async fn config_panel(db_chat_id: i64, state: &AppState) -> (String, InlineKeyboardMarkup) {
    let settings = state
        .groups
        .get(db_chat_id)
        .await
        .unwrap_or_else(|_| GroupSettings::defaults(db_chat_id));

    let text = format!(
        "⚙️ 群功能配置\n\
        AI 回复：{}\n\
        回复其他机器人：{}（每段最多 10 轮）\n\
        贝叶斯广告：{}\n\
        机器人管控：{}\n\
        AI 群管工具：{}\n\
        VL 图片审核：{}\n\
        删除服务消息：{}\n\
        网络检索：{}\n\
        点击下方按钮切换。",
        on_off(settings.ai_reply),
        on_off(settings.reply_to_bots_enabled),
        on_off(settings.bayes_enabled),
        on_off(settings.bot_guard_enabled),
        effective_status(
            settings.ai_mod_tools_enabled,
            state.config.agent.tools.enabled
        ),
        on_off(settings.vl_image_mod_enabled),
        on_off(settings.delete_service_messages_enabled),
        effective_status(
            settings.agent_web_tools_enabled,
            state.config.agent.tools.enabled
        ),
    );

    let keyboard = InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback(
                format!("AI 回复 {}", toggle_label(settings.ai_reply)),
                format!("cfg:ai_reply:{db_chat_id}"),
            ),
            InlineKeyboardButton::callback(
                format!("贝叶斯 {}", toggle_label(settings.bayes_enabled)),
                format!("cfg:bayes:{db_chat_id}"),
            ),
        ],
        vec![InlineKeyboardButton::callback(
            format!(
                "回复其他机器人 {}",
                toggle_label(settings.reply_to_bots_enabled)
            ),
            format!("cfg:reply_bots:{db_chat_id}"),
        )],
        vec![InlineKeyboardButton::callback(
            format!("机器人管控 {}", toggle_label(settings.bot_guard_enabled)),
            format!("cfg:bot_guard:{db_chat_id}"),
        )],
        vec![InlineKeyboardButton::callback(
            format!("AI 群管 {}", toggle_label(settings.ai_mod_tools_enabled)),
            format!("cfg:ai_mod:{db_chat_id}"),
        )],
        vec![InlineKeyboardButton::callback(
            format!(
                "VL 图片审核 {}",
                toggle_label(settings.vl_image_mod_enabled)
            ),
            format!("cfg:vl_image_mod:{db_chat_id}"),
        )],
        vec![InlineKeyboardButton::callback(
            format!(
                "删除服务消息 {}",
                toggle_label(settings.delete_service_messages_enabled)
            ),
            format!("cfg:delete_service:{db_chat_id}"),
        )],
        vec![InlineKeyboardButton::callback(
            format!(
                "网络检索 {}",
                toggle_label(settings.agent_web_tools_enabled)
            ),
            format!("cfg:web_tools:{db_chat_id}"),
        )],
        config_back_row(),
    ]);

    (text, keyboard)
}

fn config_back_row() -> Vec<InlineKeyboardButton> {
    vec![InlineKeyboardButton::callback("⬅️ 返回主菜单", "menu:main")]
}

pub async fn handle_callback(bot: Bot, q: CallbackQuery, state: AppState) -> ResponseResult<()> {
    let Some(data) = q.data.clone() else {
        return Ok(());
    };
    let Some(callback_message) = q.message.as_ref() else {
        bot.answer_callback_query(q.id).text("无效操作").await?;
        return Ok(());
    };
    let callback_chat = callback_message.chat();
    match state
        .menu_sessions
        .touch(
            bot.clone(),
            callback_chat.id,
            callback_message.id(),
            q.from.id,
        )
        .await?
    {
        MenuTouch::Refreshed => {}
        MenuTouch::NotOwner => {
            bot.answer_callback_query(q.id)
                .text("这不是你的配置面板，请使用 /config 打开自己的面板")
                .show_alert(true)
                .await?;
            return Ok(());
        }
        MenuTouch::Expired => {
            bot.answer_callback_query(q.id)
                .text("配置面板已失效，请重新使用 /config")
                .show_alert(true)
                .await?;
            let _ = bot
                .delete_message(callback_chat.id, callback_message.id())
                .await;
            return Ok(());
        }
    }
    if callback_chat.is_private() {
        bot.answer_callback_query(q.id)
            .text("该配置仅在群组中可用")
            .show_alert(true)
            .await?;
        return Ok(());
    }
    let member = bot.get_chat_member(callback_chat.id, q.from.id).await;
    let is_admin = member
        .as_ref()
        .is_ok_and(|m| m.kind.is_administrator() || m.kind.is_owner());
    if !is_admin {
        bot.answer_callback_query(q.id)
            .text("需要群管理员权限")
            .show_alert(true)
            .await?;
        return Ok(());
    }

    if let Some(rest) = data.strip_prefix("cfg:ai_reply:") {
        let chat_id: i64 = rest.parse().unwrap_or(0);
        if chat_id != callback_chat.id.0 {
            bot.answer_callback_query(q.id).text("无效配置目标").await?;
            return Ok(());
        }
        let settings = match state.groups.toggle_ai_reply(chat_id).await {
            Ok(s) => s,
            Err(e) => {
                warn!(?e, "toggle ai_reply failed");
                bot.answer_callback_query(q.id).text("保存失败").await?;
                return Ok(());
            }
        };
        if !settings.ai_reply {
            state.bot_conversations.clear_chat(chat_id);
        }
        bot.answer_callback_query(q.id)
            .text(format!("AI 回复已{}", on_off(settings.ai_reply)))
            .await?;
        if let Some(msg) = q.message {
            edit_config_panel(&bot, msg.chat().id, msg.id(), chat_id, &state).await?;
        }
    } else if let Some(rest) = data.strip_prefix("cfg:reply_bots:") {
        let chat_id: i64 = rest.parse().unwrap_or(0);
        if chat_id != callback_chat.id.0 {
            bot.answer_callback_query(q.id).text("无效配置目标").await?;
            return Ok(());
        }
        let settings = match state.groups.toggle_reply_to_bots(chat_id).await {
            Ok(settings) => settings,
            Err(error) => {
                warn!(?error, "toggle reply_to_bots failed");
                bot.answer_callback_query(q.id).text("保存失败").await?;
                return Ok(());
            }
        };
        if !settings.reply_to_bots_enabled {
            state.bot_conversations.clear_chat(chat_id);
        }
        bot.answer_callback_query(q.id)
            .text(format!(
                "回复其他机器人已{}",
                on_off(settings.reply_to_bots_enabled)
            ))
            .await?;
        if let Some(msg) = q.message {
            edit_config_panel(&bot, msg.chat().id, msg.id(), chat_id, &state).await?;
        }
    } else if let Some(rest) = data.strip_prefix("cfg:bayes:") {
        let chat_id: i64 = rest.parse().unwrap_or(0);
        if chat_id != callback_chat.id.0 {
            bot.answer_callback_query(q.id).text("无效配置目标").await?;
            return Ok(());
        }
        let mut settings = match state.groups.get(chat_id).await {
            Ok(s) => s,
            Err(e) => {
                warn!(?e, "get group config failed");
                bot.answer_callback_query(q.id).text("读取失败").await?;
                return Ok(());
            }
        };
        settings.bayes_enabled = !settings.bayes_enabled;
        if let Err(e) = state.groups.save(&settings).await {
            warn!(?e, "save bayes toggle failed");
            bot.answer_callback_query(q.id).text("保存失败").await?;
            return Ok(());
        }
        bot.answer_callback_query(q.id)
            .text(format!("贝叶斯已{}", on_off(settings.bayes_enabled)))
            .await?;
        if let Some(msg) = q.message {
            edit_config_panel(&bot, msg.chat().id, msg.id(), chat_id, &state).await?;
        }
    } else if let Some(rest) = data.strip_prefix("cfg:bot_guard:") {
        let chat_id: i64 = rest.parse().unwrap_or(0);
        if chat_id != callback_chat.id.0 {
            bot.answer_callback_query(q.id).text("无效配置目标").await?;
            return Ok(());
        }
        let settings = match state.groups.toggle_bot_guard(chat_id).await {
            Ok(s) => s,
            Err(e) => {
                warn!(?e, "toggle bot_guard failed");
                bot.answer_callback_query(q.id).text("保存失败").await?;
                return Ok(());
            }
        };
        bot.answer_callback_query(q.id)
            .text(format!(
                "机器人管控已{}",
                on_off(settings.bot_guard_enabled)
            ))
            .await?;
        if let Some(msg) = q.message {
            edit_config_panel(&bot, msg.chat().id, msg.id(), chat_id, &state).await?;
        }
    } else if let Some(rest) = data.strip_prefix("cfg:ai_mod:") {
        let chat_id: i64 = rest.parse().unwrap_or(0);
        if chat_id != callback_chat.id.0 {
            bot.answer_callback_query(q.id).text("无效配置目标").await?;
            return Ok(());
        }
        let settings = match state.groups.toggle_ai_mod_tools(chat_id).await {
            Ok(settings) => settings,
            Err(error) => {
                warn!(?error, "toggle ai_mod_tools failed");
                bot.answer_callback_query(q.id).text("保存失败").await?;
                return Ok(());
            }
        };
        bot.answer_callback_query(q.id)
            .text(format!(
                "AI 群管工具：{}",
                effective_status(
                    settings.ai_mod_tools_enabled,
                    state.config.agent.tools.enabled
                )
            ))
            .await?;
        if let Some(msg) = q.message {
            edit_config_panel(&bot, msg.chat().id, msg.id(), chat_id, &state).await?;
        }
    } else if let Some(rest) = data.strip_prefix("cfg:vl_image_mod:") {
        toggle_extended_feature(
            &bot,
            &q,
            &state,
            callback_chat.id,
            rest,
            "VL 图片审核",
            |id| state.groups.toggle_vl_image_mod(id),
        )
        .await?;
    } else if let Some(rest) = data.strip_prefix("cfg:delete_service:") {
        toggle_extended_feature(
            &bot,
            &q,
            &state,
            callback_chat.id,
            rest,
            "删除服务消息",
            |id| state.groups.toggle_delete_service_messages(id),
        )
        .await?;
    } else if let Some(rest) = data.strip_prefix("cfg:web_tools:") {
        toggle_extended_feature(
            &bot,
            &q,
            &state,
            callback_chat.id,
            rest,
            "Agent 网络工具",
            |id| state.groups.toggle_agent_web_tools(id),
        )
        .await?;
    } else {
        bot.answer_callback_query(q.id)
            .text("配置菜单已失效，请重新打开")
            .show_alert(true)
            .await?;
    }

    Ok(())
}

async fn toggle_extended_feature<F, Fut>(
    bot: &Bot,
    q: &CallbackQuery,
    state: &AppState,
    callback_chat_id: ChatId,
    raw_chat_id: &str,
    label: &str,
    toggle: F,
) -> ResponseResult<()>
where
    F: FnOnce(i64) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<GroupSettings>>,
{
    let chat_id: i64 = raw_chat_id.parse().unwrap_or(0);
    if chat_id != callback_chat_id.0 {
        bot.answer_callback_query(q.id.clone())
            .text("无效配置目标")
            .await?;
        return Ok(());
    }
    let settings = match toggle(chat_id).await {
        Ok(settings) => settings,
        Err(error) => {
            warn!(?error, feature = label, "toggle group feature failed");
            bot.answer_callback_query(q.id.clone())
                .text("保存失败")
                .await?;
            return Ok(());
        }
    };
    let enabled = match label {
        "VL 图片审核" => settings.vl_image_mod_enabled,
        "删除服务消息" => settings.delete_service_messages_enabled,
        "Agent 网络工具" => settings.agent_web_tools_enabled,
        _ => false,
    };
    bot.answer_callback_query(q.id.clone())
        .text(format!(
            "{label}：{}",
            effective_status(enabled, state.config.agent.tools.enabled)
        ))
        .await?;
    if let Some(message) = q.message.as_ref() {
        edit_config_panel(bot, message.chat().id, message.id(), chat_id, state).await?;
    }
    Ok(())
}

fn on_off(v: bool) -> &'static str {
    if v {
        "开启"
    } else {
        "关闭"
    }
}

fn toggle_label(current: bool) -> &'static str {
    if current {
        "→关"
    } else {
        "→开"
    }
}

fn effective_status(group_enabled: bool, global_enabled: bool) -> &'static str {
    match (group_enabled, global_enabled) {
        (true, true) => "开启",
        (true, false) => "群级开启（全局关闭，未生效）",
        (false, _) => "关闭",
    }
}

#[cfg(test)]
mod tests {
    use super::{config_back_row, effective_status, is_config_data};
    use teloxide::types::InlineKeyboardButtonKind;

    #[test]
    fn effective_status_exposes_global_block() {
        assert_eq!(
            effective_status(true, false),
            "群级开启（全局关闭，未生效）"
        );
        assert_eq!(effective_status(true, true), "开启");
        assert_eq!(effective_status(false, true), "关闭");
    }

    #[test]
    fn config_panel_has_main_menu_back_button() {
        let row = config_back_row();
        assert_eq!(row.len(), 1);
        assert!(matches!(
            &row[0].kind,
            InlineKeyboardButtonKind::CallbackData(data) if data == "menu:main"
        ));
    }

    #[test]
    fn config_callback_filter_accepts_only_cfg_namespace() {
        assert!(is_config_data(Some("cfg:ai_reply:-100")));
        assert!(is_config_data(Some("cfg:reply_bots:-100")));
        assert!(!is_config_data(Some("menu:main")));
        assert!(!is_config_data(Some("plugin:action")));
        assert!(!is_config_data(None));
    }
}
