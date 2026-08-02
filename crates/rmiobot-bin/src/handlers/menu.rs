//! `/menu` production panel. Every button maps to a capability already wired
//! into the Rust runtime; unavailable or globally disabled features are shown
//! as status instead of being presented as operational.

use crate::handlers::{
    commands::{provider_health_text, require_group_admin_user},
    config,
};
use crate::menu_session::{MenuContext, MenuOwner, MenuTouch};
use crate::state::AppState;
use rmiobot_agent::ModelHealthStatus;
use rmiobot_config::AgentConfig;
use rmiobot_storage::GroupSettings;
use teloxide::payloads::EditMessageTextSetters;
use teloxide::prelude::*;
use teloxide::types::{InlineKeyboardButton, InlineKeyboardMarkup, MessageId};
use teloxide::{ApiError, RequestError};
use tracing::{info, warn};

const CALLBACK_PREFIX: &str = "menu:";

pub fn is_menu_callback(query: &CallbackQuery) -> bool {
    query
        .data
        .as_deref()
        .is_some_and(|data| data.starts_with(CALLBACK_PREFIX))
}

pub async fn send_main_menu(
    bot: &Bot,
    chat_id: ChatId,
    owner: MenuOwner,
    context: MenuContext,
    state: &AppState,
) -> ResponseResult<()> {
    let message = bot
        .send_message(chat_id, main_menu_text(&context))
        .reply_markup(main_menu_keyboard(&context))
        .await?;
    state
        .menu_sessions
        .register(bot.clone(), chat_id, message.id, owner, context)
        .await;
    Ok(())
}

pub async fn handle_callback(
    bot: Bot,
    query: CallbackQuery,
    state: AppState,
) -> ResponseResult<()> {
    let Some(data) = query.data.as_deref() else {
        bot.answer_callback_query(query.id).text("无效操作").await?;
        return Ok(());
    };
    let Some(message) = query.message.as_ref() else {
        bot.answer_callback_query(query.id)
            .text("菜单已失效")
            .await?;
        return Ok(());
    };
    let chat_id = message.chat().id;
    let message_id = message.id();
    match state
        .menu_sessions
        .touch(bot.clone(), chat_id, message_id, query.from.id)
        .await?
    {
        MenuTouch::Refreshed => {}
        MenuTouch::NotOwner => {
            info!(
                chat_id = chat_id.0,
                message_id = message_id.0,
                user_id = query.from.id.0,
                "拒绝非菜单所有者操作"
            );
            acknowledge(
                &bot,
                &query,
                Some("这不是你的菜单，请使用 /menu 打开自己的菜单"),
                true,
            )
            .await?;
            return Ok(());
        }
        MenuTouch::Expired => {
            acknowledge(&bot, &query, Some("菜单已失效，请重新使用 /menu"), true).await?;
            let _ = bot.delete_message(chat_id, message_id).await;
            return Ok(());
        }
    }
    let Some(context) = state.menu_sessions.context(chat_id, message_id).await else {
        acknowledge(
            &bot,
            &query,
            Some("菜单上下文已失效，请重新使用 /menu"),
            true,
        )
        .await?;
        return Ok(());
    };

    info!(
        chat_id = chat_id.0,
        user_id = query.from.id.0,
        action = data,
        "收到菜单回调"
    );

    match data {
        "menu:main" => {
            acknowledge(&bot, &query, None, false).await?;
            edit_panel(
                &bot,
                chat_id,
                message_id,
                main_menu_text(&context),
                main_menu_keyboard(&context),
            )
            .await?;
        }
        "menu:ai" => {
            acknowledge(&bot, &query, None, false).await?;
            edit_panel(
                &bot,
                chat_id,
                message_id,
                "🤖 AI 与模型\n\n选择要管理的 AI 功能：",
                ai_keyboard(&context),
            )
            .await?;
        }
        "menu:agent" => {
            acknowledge(&bot, &query, None, false).await?;
            edit_panel(
                &bot,
                chat_id,
                message_id,
                "🌐 Agent、图片与语音\n\n查看工具与媒体能力状态：",
                agent_keyboard(),
            )
            .await?;
        }
        "menu:moderation" => {
            if !ensure_group_admin(&bot, &query, chat_id, &context).await? {
                return Ok(());
            }
            acknowledge(&bot, &query, None, false).await?;
            show_moderation(&bot, chat_id, message_id, &context).await?;
        }
        "menu:spam" => {
            if !ensure_group_admin(&bot, &query, chat_id, &context).await? {
                return Ok(());
            }
            acknowledge(&bot, &query, None, false).await?;
            show_spam_menu(&bot, chat_id, message_id, &context).await?;
        }
        "menu:spam:guide" => {
            acknowledge(&bot, &query, None, false).await?;
            edit_panel(
                &bot,
                chat_id,
                message_id,
                "🧪 文本训练\n\n\
                 • /feedspam <广告正文> — 投喂广告文本\n\
                 • /markham <广告记录编号> — 将误判广告纠正为正常\n\
                 也可以回复一条正常消息后发送 /markham，让模型学习正常样本。\n\
                 回复某条消息后发送 /menu，可直接通过菜单标记 Spam 或正常内容。",
                spam_back_keyboard(),
            )
            .await?;
        }
        "menu:records" => {
            if !ensure_group_admin(&bot, &query, chat_id, &context).await? {
                return Ok(());
            }
            acknowledge(&bot, &query, None, false).await?;
            edit_panel(
                &bot,
                chat_id,
                message_id,
                "📊 统计与记录\n\n选择要查看的数据：",
                records_keyboard(),
            )
            .await?;
        }
        "menu:bots" => {
            if !ensure_group_admin(&bot, &query, chat_id, &context).await? {
                return Ok(());
            }
            acknowledge(&bot, &query, None, false).await?;
            show_bot_menu(&bot, chat_id, message_id, &context).await?;
        }
        "menu:help" => {
            acknowledge(&bot, &query, None, false).await?;
            let keyboard = InlineKeyboardMarkup::new(vec![
                vec![InlineKeyboardButton::callback("ℹ️ 系统信息", "menu:info")],
                vec![InlineKeyboardButton::callback(
                    "⬅️ 返回功能中心",
                    "menu:main",
                )],
            ]);
            edit_panel(&bot, chat_id, message_id, help_text(&context), keyboard).await?;
        }
        "menu:models" => {
            acknowledge(&bot, &query, None, false).await?;
            show_models(&bot, chat_id, message_id, &state).await?;
        }
        "menu:config" => {
            if message.chat().is_private() {
                acknowledge(&bot, &query, Some("群功能配置仅在群聊中可用"), true).await?;
                return Ok(());
            }
            if !require_group_admin_user(&bot, chat_id, query.from.id).await? {
                acknowledge(&bot, &query, Some("需要群管理员权限"), true).await?;
                return Ok(());
            }
            acknowledge(&bot, &query, Some("已打开群功能配置"), false).await?;
            config::edit_config_panel(&bot, chat_id, message_id, chat_id.0, &state).await?;
        }
        "menu:tools" => {
            acknowledge(&bot, &query, None, false).await?;
            let text = tools_status(chat_id, &state).await;
            edit_panel(&bot, chat_id, message_id, text, back_keyboard()).await?;
        }
        "menu:media" => {
            acknowledge(&bot, &query, None, false).await?;
            edit_panel(
                &bot,
                chat_id,
                message_id,
                media_status(&state),
                back_keyboard(),
            )
            .await?;
        }
        "menu:prompt" => {
            acknowledge(&bot, &query, None, false).await?;
            let text = if message.chat().is_private() {
                "🎭 人设设置\n\n当前 Rust 版人设按群保存，请在群聊使用：\n\
                 • /prompt — 查看当前人设\n\
                 • /prompt <内容> — 设置人设（管理员）\n\
                 • /prompt reset — 恢复默认"
            } else {
                "🎭 人设设置\n\n\
                 • /prompt — 查看本群当前人设\n\
                 • /prompt <内容> — 设置本群人设（管理员）\n\
                 • /prompt reset — 恢复默认"
            };
            edit_panel(&bot, chat_id, message_id, text, back_keyboard()).await?;
        }
        "menu:features" => {
            acknowledge(&bot, &query, None, false).await?;
            edit_panel(
                &bot,
                chat_id,
                message_id,
                "📋 功能列表\n\n\
                 • 流式 AI 对话与续聊\n\
                 • 会话级模型选择\n\
                 • 图片理解与语音转文字入口\n\
                 • 群人设与七项群功能配置\n\
                 • 贝叶斯广告识别与 BotGuard\n\
                 • warn / mute / kick / ban / del 群管\n\
                 • WebFetch、群历史与可选 WebSearch Agent 工具",
                back_keyboard(),
            )
            .await?;
        }
        "menu:info" => {
            acknowledge(&bot, &query, None, false).await?;
            let agent = &state.config.agent;
            let text = format!(
                "ℹ️ RmioBot\n\n运行模式：{}\nAgent：{}\n流式输出：{}\n默认模型：{}\n可选模型：{} 个",
                state.config.runtime.mode,
                on_off(agent.enabled),
                on_off(agent.streaming),
                agent.default_model,
                available_models(agent).len()
            );
            edit_panel(&bot, chat_id, message_id, text, back_keyboard()).await?;
        }
        _ if data.starts_with("menu:record:") => {
            if !ensure_group_admin(&bot, &query, chat_id, &context).await? {
                return Ok(());
            }
            acknowledge(&bot, &query, None, false).await?;
            let kind = data.strip_prefix("menu:record:").unwrap_or_default();
            let text = record_text(kind, chat_id.0, &state).await;
            edit_panel(&bot, chat_id, message_id, text, records_back_keyboard()).await?;
        }
        _ if data.starts_with("menu:confirm:") => {
            if !ensure_group_admin(&bot, &query, chat_id, &context).await? {
                return Ok(());
            }
            let action = data.strip_prefix("menu:confirm:").unwrap_or_default();
            let Some(target) = context.target.as_ref() else {
                acknowledge(&bot, &query, Some("请先回复目标消息后发送 /menu"), true).await?;
                return Ok(());
            };
            acknowledge(&bot, &query, None, false).await?;
            edit_panel(
                &bot,
                chat_id,
                message_id,
                format!(
                    "⚠️ 确认操作\n\n目标：{}（{}）\n操作：{}\n\n确定执行吗？",
                    target.label,
                    target.user_id.0,
                    action_label(action)
                ),
                confirm_keyboard(action),
            )
            .await?;
        }
        _ if data.starts_with("menu:execute:") => {
            if !ensure_group_admin(&bot, &query, chat_id, &context).await? {
                return Ok(());
            }
            let action = data.strip_prefix("menu:execute:").unwrap_or_default();
            acknowledge(&bot, &query, Some("正在执行"), false).await?;
            let result =
                execute_menu_action(&bot, &state, chat_id, query.from.id, action, &context).await;
            edit_panel(
                &bot,
                chat_id,
                message_id,
                result,
                InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
                    "⬅️ 返回功能中心",
                    "menu:main",
                )]]),
            )
            .await?;
        }
        _ if data.starts_with("menu:model:") => {
            let index = data
                .strip_prefix("menu:model:")
                .and_then(|raw| raw.parse::<usize>().ok());
            let models = available_models(&state.config.agent);
            let Some((model_id, label)) = index.and_then(|index| models.get(index)) else {
                acknowledge(&bot, &query, Some("模型菜单已过期，请重新打开"), true).await?;
                return Ok(());
            };
            let current = state
                .sessions
                .selected_model(chat_id.0)
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| state.config.agent.default_model.clone());
            if &current == model_id {
                acknowledge(&bot, &query, Some("当前已使用该模型"), false).await?;
                return Ok(());
            }
            if !message.chat().is_private()
                && !require_group_admin_user(&bot, chat_id, query.from.id).await?
            {
                acknowledge(&bot, &query, Some("群聊中仅管理员可切换模型"), true).await?;
                return Ok(());
            }
            if let Err(error) = state.sessions.set_selected_model(chat_id.0, model_id).await {
                warn!(
                    ?error,
                    chat_id = chat_id.0,
                    model_id,
                    "菜单保存模型选择失败"
                );
                acknowledge(&bot, &query, Some("模型切换保存失败"), true).await?;
                return Ok(());
            }
            info!(
                chat_id = chat_id.0,
                user_id = query.from.id.0,
                model_id,
                "菜单切换模型成功"
            );
            acknowledge(&bot, &query, Some(&format!("已切换到 {label}")), false).await?;
            show_models(&bot, chat_id, message_id, &state).await?;
        }
        _ => {
            acknowledge(&bot, &query, Some("未知菜单操作"), true).await?;
        }
    }

    Ok(())
}

pub async fn handle_unknown_callback(bot: Bot, query: CallbackQuery) -> ResponseResult<()> {
    bot.answer_callback_query(query.id)
        .text("按钮已失效，请重新打开菜单")
        .show_alert(true)
        .await?;
    Ok(())
}

async fn show_models(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    state: &AppState,
) -> ResponseResult<()> {
    render_model_menu(bot, chat_id, message_id, state).await?;

    let models = available_models(&state.config.agent);
    let model_ids: Vec<_> = models.iter().map(|(id, _)| id.clone()).collect();
    let due = state
        .agent_client
        .model_health()
        .claim_due(&model_ids)
        .await;
    if !due.is_empty() {
        let bot = bot.clone();
        let state = state.clone();
        tokio::spawn(async move {
            for model_id in due {
                state.agent_client.probe_model(&model_id).await;
            }
            if let Err(error) = render_model_menu(&bot, chat_id, message_id, &state).await {
                warn!(?error, chat_id = chat_id.0, "模型健康探测后刷新菜单失败");
            }
        });
    }
    Ok(())
}

async fn render_model_menu(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    state: &AppState,
) -> ResponseResult<()> {
    let models = available_models(&state.config.agent);
    let model_ids: Vec<_> = models.iter().map(|(id, _)| id.clone()).collect();
    let health = state
        .agent_client
        .model_health()
        .snapshots(&model_ids)
        .await;
    let current = state
        .sessions
        .selected_model(chat_id.0)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| state.config.agent.default_model.clone());
    let keyboard = InlineKeyboardMarkup::new(
        models
            .iter()
            .enumerate()
            .map(|(index, (id, label))| {
                let marker = if id == &current { "✅ " } else { "" };
                let status = health
                    .get(id)
                    .copied()
                    .unwrap_or(ModelHealthStatus::Unknown);
                vec![InlineKeyboardButton::callback(
                    format!("{marker}{} {label}", model_health_badge(status)),
                    format!("menu:model:{index}"),
                )]
            })
            .chain(std::iter::once(vec![InlineKeyboardButton::callback(
                "⬅️ 返回主菜单",
                "menu:main",
            )]))
            .collect::<Vec<_>>(),
    );
    edit_panel(
        bot,
        chat_id,
        message_id,
        format!(
            "🤖 模型选择\n\n当前模型：{current}\n\
             🟢 可用　🔄 检测中　🟠 限流/超时　🔴 不可用　⚫ 已退役　⚪ 未知\n\
             状态会根据实际请求和按需探测自动恢复。\n\nProvider 状态：\n{}",
            provider_health_text(state).await
        ),
        keyboard,
    )
    .await
}

fn model_health_badge(status: ModelHealthStatus) -> &'static str {
    match status {
        ModelHealthStatus::Healthy => "🟢",
        ModelHealthStatus::Checking => "🔄",
        ModelHealthStatus::RateLimited | ModelHealthStatus::Timeout => "🟠",
        ModelHealthStatus::Unavailable => "🔴",
        ModelHealthStatus::Retired => "⚫",
        ModelHealthStatus::Unknown => "⚪",
    }
}

fn ai_keyboard(context: &MenuContext) -> InlineKeyboardMarkup {
    let mut rows = vec![vec![InlineKeyboardButton::callback(
        "🤖 模型选择",
        "menu:models",
    )]];
    if context.is_group {
        rows.push(vec![
            InlineKeyboardButton::callback("🎭 群人设", "menu:prompt"),
            InlineKeyboardButton::callback("⚙️ 群配置", "menu:config"),
        ]);
    }
    rows.push(vec![InlineKeyboardButton::callback(
        "⬅️ 返回功能中心",
        "menu:main",
    )]);
    InlineKeyboardMarkup::new(rows)
}

fn agent_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback("🌐 Agent 工具", "menu:tools"),
            InlineKeyboardButton::callback("🖼 图片 / 语音", "menu:media"),
        ],
        vec![InlineKeyboardButton::callback(
            "⬅️ 返回功能中心",
            "menu:main",
        )],
    ])
}

async fn show_moderation(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    context: &MenuContext,
) -> ResponseResult<()> {
    let target = target_text(context);
    let keyboard = InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback("⚠️ 警告", "menu:confirm:warn"),
            InlineKeyboardButton::callback("🗑 删除消息", "menu:confirm:delete"),
        ],
        vec![
            InlineKeyboardButton::callback("🔇 禁言 10 分钟", "menu:confirm:mute10m"),
            InlineKeyboardButton::callback("🔇 禁言 1 小时", "menu:confirm:mute1h"),
        ],
        vec![
            InlineKeyboardButton::callback("🔇 禁言 1 天", "menu:confirm:mute1d"),
            InlineKeyboardButton::callback("🔊 解除禁言", "menu:confirm:unmute"),
        ],
        vec![
            InlineKeyboardButton::callback("👢 踢出", "menu:confirm:kick"),
            InlineKeyboardButton::callback("🔨 封禁", "menu:confirm:ban"),
        ],
        vec![
            InlineKeyboardButton::callback("🙈 加入忽略", "menu:confirm:ignore"),
            InlineKeyboardButton::callback("👁 取消忽略", "menu:confirm:unignore"),
        ],
        vec![InlineKeyboardButton::callback(
            "⬅️ 返回功能中心",
            "menu:main",
        )],
    ]);
    edit_panel(
        bot,
        chat_id,
        message_id,
        format!(
            "🛡 群管操作\n\n{target}\n\n\
             操作均需二次确认。若未选择目标，请先回复目标用户的消息后发送 /menu。"
        ),
        keyboard,
    )
    .await
}

async fn show_spam_menu(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    context: &MenuContext,
) -> ResponseResult<()> {
    edit_panel(
        bot,
        chat_id,
        message_id,
        format!("🚫 广告与训练\n\n{}\n\n选择操作：", target_text(context)),
        InlineKeyboardMarkup::new(vec![
            vec![
                InlineKeyboardButton::callback("🚫 标记 Spam", "menu:confirm:markspam"),
                InlineKeyboardButton::callback("✅ 标记正常（Ham）", "menu:confirm:markham"),
            ],
            vec![
                InlineKeyboardButton::callback("📋 广告记录", "menu:record:spam"),
                InlineKeyboardButton::callback("🧪 文本训练说明", "menu:spam:guide"),
            ],
            vec![InlineKeyboardButton::callback(
                "⬅️ 返回功能中心",
                "menu:main",
            )],
        ]),
    )
    .await
}

async fn show_bot_menu(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    context: &MenuContext,
) -> ResponseResult<()> {
    edit_panel(
        bot,
        chat_id,
        message_id,
        format!("🤖 机器人管理\n\n{}\n\n选择操作：", target_text(context)),
        InlineKeyboardMarkup::new(vec![
            vec![
                InlineKeyboardButton::callback("✅ 加入白名单", "menu:confirm:allowbot"),
                InlineKeyboardButton::callback("➖ 移出白名单", "menu:confirm:unallowbot"),
            ],
            vec![InlineKeyboardButton::callback(
                "📋 机器人列表",
                "menu:record:bots",
            )],
            vec![InlineKeyboardButton::callback(
                "⬅️ 返回功能中心",
                "menu:main",
            )],
        ]),
    )
    .await
}

fn records_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback("📊 7 天统计", "menu:record:stats"),
            InlineKeyboardButton::callback("🚫 广告记录", "menu:record:spam"),
        ],
        vec![
            InlineKeyboardButton::callback("🔨 封禁记录", "menu:record:bans"),
            InlineKeyboardButton::callback("🙈 忽略列表", "menu:record:ignored"),
        ],
        vec![InlineKeyboardButton::callback(
            "🤖 机器人列表",
            "menu:record:bots",
        )],
        vec![InlineKeyboardButton::callback(
            "⬅️ 返回功能中心",
            "menu:main",
        )],
    ])
}

fn records_back_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![InlineKeyboardButton::callback(
            "⬅️ 返回统计与记录",
            "menu:records",
        )],
        vec![InlineKeyboardButton::callback("🏠 功能中心", "menu:main")],
    ])
}

fn spam_back_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![InlineKeyboardButton::callback(
            "⬅️ 返回广告与训练",
            "menu:spam",
        )],
        vec![InlineKeyboardButton::callback("🏠 功能中心", "menu:main")],
    ])
}

fn target_text(context: &MenuContext) -> String {
    context
        .target
        .as_ref()
        .map(|target| format!("当前目标：{}（{}）", target.label, target.user_id.0))
        .unwrap_or_else(|| "当前目标：未选择".into())
}

fn help_text(context: &MenuContext) -> &'static str {
    if context.is_group {
        "📋 群聊功能\n\n\
         • @机器人或回复机器人：AI 对话\n\
         • 回复目标消息后发送 /menu：打开可执行群管向导\n\
         • /prompt <内容>：设置群人设\n\
         • /feedspam <文本>：投喂广告样本\n\
         • /markham <编号>：纠正广告误判；也可回复正常消息训练\n\n\
         其余已实现功能均可从功能中心进入。"
    } else {
        "📋 私聊功能\n\n\
         • 直接发送文字进行 AI 对话\n\
         • 发送图片进行视觉理解\n\
         • 发送语音进行转写与对话\n\
         • 在 AI 与模型中切换模型\n\n\
         群管、统计和群配置仅在群聊可用。"
    }
}

async fn ensure_group_admin(
    bot: &Bot,
    query: &CallbackQuery,
    chat_id: ChatId,
    context: &MenuContext,
) -> ResponseResult<bool> {
    if !context.is_group {
        acknowledge(bot, query, Some("该功能仅在群聊可用"), true).await?;
        return Ok(false);
    }
    if !require_group_admin_user(bot, chat_id, query.from.id).await? {
        acknowledge(bot, query, Some("需要群管理员权限"), true).await?;
        return Ok(false);
    }
    Ok(true)
}

fn action_label(action: &str) -> &'static str {
    match action {
        "warn" => "警告",
        "delete" => "删除目标消息",
        "mute10m" => "禁言 10 分钟",
        "mute1h" => "禁言 1 小时",
        "mute1d" => "禁言 1 天",
        "unmute" => "解除禁言",
        "kick" => "踢出群组",
        "ban" => "封禁",
        "ignore" => "加入忽略列表",
        "unignore" => "移出忽略列表",
        "markspam" => "标记 Spam 并训练",
        "markham" => "标记正常内容并训练",
        "allowbot" => "机器人加入白名单",
        "unallowbot" => "机器人移出白名单",
        _ => "未知操作",
    }
}

fn confirm_keyboard(action: &str) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback("✅ 确认执行", format!("menu:execute:{action}")),
            InlineKeyboardButton::callback("❌ 取消", "menu:main"),
        ],
        vec![InlineKeyboardButton::callback(
            "⬅️ 返回功能中心",
            "menu:main",
        )],
    ])
}

async fn record_text(kind: &str, chat_id: i64, state: &AppState) -> String {
    match kind {
        "stats" => match state.moderation.violation_stats(chat_id, 7).await {
            Ok(stats) => format!(
                "📊 违规统计（最近 7 天）\n\n总违规：{}\n广告：{}\n诈骗：{}\n色情：{}\n赌博：{}\n其他/手动：{}",
                stats.total, stats.spam, stats.scam, stats.porno, stats.gambling, stats.other
            ),
            Err(error) => {
                warn!(?error, chat_id, "菜单查询违规统计失败");
                "⚠️ 违规统计查询失败，请稍后重试。".into()
            }
        },
        "spam" => match state.bayes.list_spam(chat_id, 10).await {
            Ok(records) if records.is_empty() => "📭 本群暂无广告记录。".into(),
            Ok(records) => {
                let mut lines = vec![format!("📋 近期广告记录（{} 条）", records.len())];
                for record in records {
                    let preview: String = record
                        .message_text
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(80)
                        .collect();
                    lines.push(format!("#{} · p={:.2} · {}", record.id, record.p_spam, preview));
                }
                lines.push("\n误判纠正：/markham <编号>（或回复正常消息后使用 /markham）".into());
                lines.join("\n")
            }
            Err(error) => {
                warn!(?error, chat_id, "菜单查询广告记录失败");
                "⚠️ 广告记录查询失败，请稍后重试。".into()
            }
        },
        "bans" => match state.moderation.list_active_bans(chat_id).await {
            Ok(records) if records.is_empty() => "📭 本群暂无有效封禁记录。".into(),
            Ok(records) => {
                let mut lines = vec![format!("🔨 当前封禁记录（{} 条）", records.len())];
                for record in records.into_iter().take(20) {
                    let who = if record.username.trim().is_empty() {
                        record.user_id.to_string()
                    } else {
                        record.username
                    };
                    lines.push(format!("• {who}（{}）— {}", record.user_id, record.reason));
                }
                lines.join("\n")
            }
            Err(error) => {
                warn!(?error, chat_id, "菜单查询封禁记录失败");
                "⚠️ 封禁记录查询失败，请稍后重试。".into()
            }
        },
        "ignored" => match state.moderation.list_ignored(chat_id).await {
            Ok(users) if users.is_empty() => "📭 本群暂无被忽略用户。".into(),
            Ok(users) => {
                let mut lines = vec![format!("🙈 忽略用户列表（{} 人）", users.len())];
                for user in users.into_iter().take(30) {
                    let label = if user.username.trim().is_empty() {
                        user.user_id.to_string()
                    } else {
                        user.username
                    };
                    lines.push(format!("• {label}（{}）", user.user_id));
                }
                lines.join("\n")
            }
            Err(error) => {
                warn!(?error, chat_id, "菜单查询忽略列表失败");
                "⚠️ 忽略列表查询失败，请稍后重试。".into()
            }
        },
        "bots" => crate::handlers::bot_guard::format_listbots(state, chat_id).await,
        _ => "未知记录类型。".into(),
    }
}

async fn execute_menu_action(
    bot: &Bot,
    state: &AppState,
    chat_id: ChatId,
    operator: UserId,
    action: &str,
    context: &MenuContext,
) -> String {
    let Some(target) = context.target.as_ref() else {
        return "⚠️ 目标已失效，请回复目标消息后重新发送 /menu。".into();
    };
    let moderation = match action {
        "warn" => Some((crate::handlers::moderation::ModAction::Warn, None)),
        "delete" => Some((crate::handlers::moderation::ModAction::Delete, None)),
        "mute10m" => Some((crate::handlers::moderation::ModAction::Mute, Some(600))),
        "mute1h" => Some((crate::handlers::moderation::ModAction::Mute, Some(3600))),
        "mute1d" => Some((crate::handlers::moderation::ModAction::Mute, Some(86_400))),
        "unmute" => Some((crate::handlers::moderation::ModAction::Unmute, None)),
        "kick" => Some((crate::handlers::moderation::ModAction::Kick, None)),
        "ban" => Some((crate::handlers::moderation::ModAction::Ban, None)),
        _ => None,
    };
    if let Some((mod_action, duration)) = moderation {
        return crate::handlers::moderation::execute_moderation(
            bot,
            state,
            chat_id,
            operator.0 as i64,
            mod_action,
            target.user_id,
            &target.label,
            Some(target.message_id),
            duration,
        )
        .await;
    }

    match action {
        "ignore" => {
            match bot.get_chat_member(chat_id, target.user_id).await {
                Ok(member) if member.kind.is_administrator() || member.kind.is_owner() => {
                    return "❌ 不能忽略群管理员或群主。".into();
                }
                Err(error) => {
                    warn!(?error, "菜单忽略用户前校验失败");
                    return "⚠️ 无法确认目标成员身份。".into();
                }
                Ok(_) => {}
            }
            match state
                .moderation
                .ignore_user(
                    chat_id.0,
                    target.user_id.0 as i64,
                    &target.label,
                    operator.0 as i64,
                )
                .await
            {
                Ok(()) => format!("🙈 已忽略 {}。", target.label),
                Err(error) => {
                    warn!(?error, "菜单保存忽略用户失败");
                    "⚠️ 忽略用户失败。".into()
                }
            }
        }
        "unignore" => match state
            .moderation
            .unignore_user(chat_id.0, target.user_id.0 as i64)
            .await
        {
            Ok(true) => format!("👁 已取消忽略 {}。", target.label),
            Ok(false) => format!("ℹ️ {} 不在忽略列表中。", target.label),
            Err(error) => {
                warn!(?error, "菜单取消忽略失败");
                "⚠️ 取消忽略失败。".into()
            }
        },
        "markspam" | "markham" => {
            if target.text.trim().is_empty() {
                return "⚠️ 目标消息没有可训练的文本。".into();
            }
            let result = if action == "markspam" {
                state
                    .bayes
                    .train_spam(&target.text, Some(chat_id.0), Some(operator.0 as i64))
                    .await
            } else {
                state
                    .bayes
                    .train_ham(&target.text, Some(chat_id.0), Some(operator.0 as i64))
                    .await
            };
            match result {
                Ok(()) => {
                    if action == "markspam" {
                        if let Err(error) = state
                            .bayes
                            .record_spam(
                                chat_id.0,
                                Some(target.message_id.0),
                                Some(target.user_id.0 as i64),
                                &target.label,
                                &target.text,
                                1.0,
                                rmiobot_storage::SPAM_LABEL_SPAM,
                                "menu:markspam",
                                "train_delete",
                            )
                            .await
                        {
                            warn!(?error, "菜单广告训练记录保存失败");
                        }
                        if let Err(error) = bot.delete_message(chat_id, target.message_id).await {
                            warn!(
                                ?error,
                                message_id = target.message_id.0,
                                "菜单标记广告后删除原消息失败"
                            );
                            return "✅ 已标记 Spam 并完成训练，但删除原消息失败（可能权限不足）。"
                                .into();
                        }
                        "✅ 已标记 Spam、完成训练并删除原消息。".into()
                    } else {
                        "✅ 已标记为正常内容并完成训练（原消息保留）。".into()
                    }
                }
                Err(error) => {
                    warn!(?error, action, "菜单训练广告模型失败");
                    "⚠️ 模型训练失败。".into()
                }
            }
        }
        "allowbot" => {
            if !target.is_bot {
                return "⚠️ 当前目标不是机器人。".into();
            }
            match state
                .bot_guard
                .add_whitelist(
                    chat_id.0,
                    target.user_id.0 as i64,
                    &target.label,
                    operator.0 as i64,
                )
                .await
            {
                Ok(()) => format!("✅ 已将 {} 加入机器人白名单。", target.label),
                Err(error) => {
                    warn!(?error, "菜单加入机器人白名单失败");
                    "⚠️ 保存机器人白名单失败。".into()
                }
            }
        }
        "unallowbot" => match state
            .bot_guard
            .remove_whitelist(chat_id.0, target.user_id.0 as i64)
            .await
        {
            Ok(true) => format!("✅ 已将 {} 移出机器人白名单。", target.label),
            Ok(false) => format!("ℹ️ {} 不在机器人白名单中。", target.label),
            Err(error) => {
                warn!(?error, "菜单移出机器人白名单失败");
                "⚠️ 更新机器人白名单失败。".into()
            }
        },
        _ => "⚠️ 未知操作，未执行任何变更。".into(),
    }
}

async fn tools_status(chat_id: ChatId, state: &AppState) -> String {
    let tools = &state.config.agent.tools;
    let group_settings = if chat_id.0 < 0 {
        Some(
            state
                .groups
                .get(chat_id.0)
                .await
                .unwrap_or_else(|_| GroupSettings::defaults(chat_id.0)),
        )
    } else {
        None
    };
    let group_web_enabled = group_settings
        .as_ref()
        .is_some_and(|settings| settings.agent_web_tools_enabled);
    let group_moderation_enabled = group_settings
        .as_ref()
        .is_some_and(|settings| settings.ai_mod_tools_enabled);
    let websearch_ready = tools.websearch_enabled
        && !tools.websearch_url.trim().is_empty()
        && (!tools.websearch_api_key.trim().is_empty()
            || tools.websearch_url.starts_with("http://127.0.0.1:")
            || tools.websearch_url.starts_with("http://localhost:"));
    let rag_status = state.rag.as_ref().map_or("关闭", |rag| rag.backend_name());

    format!(
        "🌐 Agent 工具状态\n\n\
         Agent 工具总开关：{}\n\
         当前时间：可用\n\
         天气查询：{}\n\
         WebFetch：{}\n\
         WebSearch：{}\n\
         群历史检索：{}（RAG：{}）\n\
         本群网络工具：{}\n\
         本群 AI 群管：{}\n\n\
         只有总开关及对应子开关均开启时工具才会执行。\
         群管理员可通过 /config 调整本群网络工具。",
        on_off(tools.enabled),
        on_off(tools.enabled && tools.weather_enabled),
        on_off(tools.enabled && tools.webfetch_enabled),
        on_off(tools.enabled && websearch_ready),
        on_off(tools.enabled && tools.group_history_enabled),
        rag_status,
        if chat_id.0 < 0 {
            effective_status(group_web_enabled, tools.enabled)
        } else {
            "仅群聊适用"
        },
        if chat_id.0 < 0 {
            effective_status(group_moderation_enabled, tools.enabled)
        } else {
            "仅群聊适用"
        }
    )
}

fn media_status(state: &AppState) -> String {
    let agent = &state.config.agent;
    let vision_ready = !agent.vision_model.trim().is_empty()
        || agent.models.iter().any(|model| {
            model
                .capabilities
                .iter()
                .any(|capability| capability == "vision")
        });
    let transcription_configured = !agent.transcription_model.trim().is_empty();
    format!(
        "🖼 图片与语音\n\n\
         图片理解：{}\n\
         语音转文字入口：{}\n\
         单个媒体上限：{} MiB\n\n\
         直接发送图片或 Telegram 语音即可。语音识别还要求当前 Provider \
         兼容 /audio/transcriptions；不兼容时会返回明确错误。",
        configured(vision_ready),
        configured(transcription_configured),
        agent.media_max_bytes / 1024 / 1024
    )
}

fn available_models(agent: &AgentConfig) -> Vec<(String, String)> {
    let default_label = agent
        .models
        .iter()
        .find(|model| model.id == agent.default_model)
        .and_then(|model| non_empty_label(&model.label))
        .unwrap_or_else(|| agent.default_model.clone());
    let mut models = vec![(agent.default_model.clone(), default_label)];
    for model in &agent.models {
        if models.iter().any(|(id, _)| id == &model.id) {
            continue;
        }
        let label = non_empty_label(&model.label).unwrap_or_else(|| model.id.clone());
        models.push((model.id.clone(), label));
    }
    models
}

fn non_empty_label(label: &str) -> Option<String> {
    let label = label.trim();
    (!label.is_empty()).then(|| label.to_string())
}

async fn acknowledge(
    bot: &Bot,
    query: &CallbackQuery,
    text: Option<&str>,
    alert: bool,
) -> ResponseResult<()> {
    let mut request = bot
        .answer_callback_query(query.id.clone())
        .show_alert(alert);
    if let Some(text) = text {
        request = request.text(text);
    }
    if let Err(error) = request.await {
        // Telegram 偶尔会让 AnswerCallbackQuery 超时或在重试时报告 query 已过期。
        // 回调确认只是关闭客户端 loading，不应阻断后续 EditMessageText 或群管动作。
        warn!(
            ?error,
            callback_id = %query.id,
            "菜单回调确认失败，继续执行按钮操作"
        );
    }
    Ok(())
}

async fn edit_panel(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    text: impl Into<String>,
    keyboard: InlineKeyboardMarkup,
) -> ResponseResult<()> {
    match bot
        .edit_message_text(chat_id, message_id, text)
        .reply_markup(keyboard)
        .await
    {
        Ok(_) | Err(RequestError::Api(ApiError::MessageNotModified)) => Ok(()),
        Err(error) => Err(error),
    }
}

fn main_menu_text(context: &MenuContext) -> String {
    let target = context
        .target
        .as_ref()
        .map(|target| format!("\n当前目标：{}（{}）", target.label, target.user_id.0))
        .unwrap_or_default();
    format!("🛠 RmioBot 功能中心\n\n请选择功能分类：{target}")
}

fn main_menu_keyboard(context: &MenuContext) -> InlineKeyboardMarkup {
    let mut rows = Vec::new();
    if context.is_group {
        rows.push(vec![
            InlineKeyboardButton::callback("🤖 AI 对话与模型", "menu:ai"),
            InlineKeyboardButton::callback("⚙️ 群功能配置", "menu:config"),
        ]);
        rows.push(vec![
            InlineKeyboardButton::callback("🛡 群管操作", "menu:moderation"),
            InlineKeyboardButton::callback("🚫 广告与训练", "menu:spam"),
        ]);
        rows.push(vec![
            InlineKeyboardButton::callback("📊 统计与记录", "menu:records"),
            InlineKeyboardButton::callback("🤖 机器人管理", "menu:bots"),
        ]);
        rows.push(vec![
            InlineKeyboardButton::callback("🎭 群人设", "menu:prompt"),
            InlineKeyboardButton::callback("ℹ️ 帮助与系统", "menu:help"),
        ]);
    } else {
        rows.push(vec![InlineKeyboardButton::callback(
            "🤖 AI 对话与模型",
            "menu:ai",
        )]);
    }
    rows.push(vec![
        InlineKeyboardButton::callback("🌐 Agent 工具", "menu:tools"),
        InlineKeyboardButton::callback("🖼 图片与语音", "menu:media"),
    ]);
    if !context.is_group {
        rows.push(vec![InlineKeyboardButton::callback(
            "ℹ️ 帮助与系统",
            "menu:help",
        )]);
    }
    InlineKeyboardMarkup::new(rows)
}

fn back_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
        "⬅️ 返回主菜单",
        "menu:main",
    )]])
}

fn on_off(enabled: bool) -> &'static str {
    if enabled {
        "开启"
    } else {
        "关闭"
    }
}

fn configured(enabled: bool) -> &'static str {
    if enabled {
        "已配置"
    } else {
        "未配置"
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
    use super::*;

    #[test]
    fn model_menu_deduplicates_default_model() {
        let mut agent = AgentConfig {
            default_model: "model-a".into(),
            ..AgentConfig::default()
        };
        agent.models = vec![
            rmiobot_config::AgentModelConfig {
                id: "model-a".into(),
                provider: String::new(),
                upstream_id: String::new(),
                label: "Model A".into(),
                capabilities: vec![],
            },
            rmiobot_config::AgentModelConfig {
                id: "model-b".into(),
                provider: String::new(),
                upstream_id: String::new(),
                label: String::new(),
                capabilities: vec![],
            },
        ];

        assert_eq!(
            available_models(&agent),
            vec![
                ("model-a".into(), "Model A".into()),
                ("model-b".into(), "model-b".into())
            ]
        );
    }

    #[test]
    fn model_health_badges_cover_recovery_states() {
        assert_eq!(model_health_badge(ModelHealthStatus::Healthy), "🟢");
        assert_eq!(model_health_badge(ModelHealthStatus::Checking), "🔄");
        assert_eq!(model_health_badge(ModelHealthStatus::RateLimited), "🟠");
        assert_eq!(model_health_badge(ModelHealthStatus::Retired), "⚫");
        assert_eq!(model_health_badge(ModelHealthStatus::Unknown), "⚪");
    }

    #[test]
    fn main_menu_callbacks_stay_within_telegram_limit() {
        for row in main_menu_keyboard(&MenuContext::default()).inline_keyboard {
            for button in row {
                if let teloxide::types::InlineKeyboardButtonKind::CallbackData(data) = button.kind {
                    assert!(data.len() <= 64);
                    assert!(data.starts_with(CALLBACK_PREFIX));
                }
            }
        }
    }

    #[test]
    fn submenu_back_button_returns_to_main_menu() {
        let keyboard = back_keyboard();
        assert!(matches!(
            &keyboard.inline_keyboard[0][0].kind,
            teloxide::types::InlineKeyboardButtonKind::CallbackData(data)
                if data == "menu:main"
        ));
    }
}
