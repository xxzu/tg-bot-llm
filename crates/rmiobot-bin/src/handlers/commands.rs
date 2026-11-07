use crate::handlers::config;
use crate::state::AppState;
use rmiobot_agent::ProviderHealthSnapshot;
use teloxide::payloads::SetMyCommandsSetters;
use teloxide::prelude::*;
use teloxide::types::{BotCommand, BotCommandScope};
use tokio::time::{sleep, Duration};
use tracing::{debug, info, warn};

const TELEGRAM_CHANNEL_BOT_ID: u64 = 136_817_688;
const TELEGRAM_GROUP_ANONYMOUS_BOT_ID: u64 = 1_087_968_824;

/// Register the commands implemented by this handler so Telegram clients can
/// render the bot menu. Registration is best-effort: a transient Telegram
/// outage must not prevent the dispatcher from serving updates.
pub fn register_menu(bot: Bot) {
    tokio::spawn(async move {
        match sync_command_scopes(&bot).await {
            Ok(commands) => info!(commands, scopes = 4, "Telegram 命令菜单注册成功"),
            Err(error) => {
                warn!(?error, "Telegram 命令菜单注册失败，5 秒后重试");
                sleep(Duration::from_secs(5)).await;
                match sync_command_scopes(&bot).await {
                    Ok(commands) => {
                        info!(commands, scopes = 4, "Telegram 命令菜单重试注册成功");
                    }
                    Err(error) => {
                        warn!(?error, "Telegram 命令菜单重试注册失败");
                    }
                }
            }
        }
    });
}

async fn sync_command_scopes(bot: &Bot) -> ResponseResult<usize> {
    let scopes = command_scopes();
    let command_count = scopes.iter().map(|(_, commands)| commands.len()).sum();
    for (scope, commands) in scopes {
        bot.set_my_commands(commands).scope(scope).await?;
    }
    Ok(command_count)
}

fn command_scopes() -> Vec<(BotCommandScope, Vec<BotCommand>)> {
    vec![
        (BotCommandScope::Default, private_commands()),
        (BotCommandScope::AllPrivateChats, private_commands()),
        (BotCommandScope::AllGroupChats, group_commands()),
        (
            BotCommandScope::AllChatAdministrators,
            group_admin_commands(),
        ),
    ]
}

fn commands(items: &[(&str, &str)]) -> Vec<BotCommand> {
    items
        .iter()
        .map(|(command, description)| BotCommand::new(*command, *description))
        .collect()
}

fn private_commands() -> Vec<BotCommand> {
    commands(&[
        ("start", "开始使用 RmioBot"),
        ("help", "查看私聊使用帮助"),
        ("menu", "打开工具菜单"),
        ("models", "查看可选模型"),
        ("model", "切换当前会话模型"),
        ("grouphelp", "查看群管功能说明"),
    ])
}

fn group_commands() -> Vec<BotCommand> {
    commands(&[
        ("start", "开始使用 RmioBot"),
        ("help", "查看使用帮助"),
        ("menu", "打开工具菜单"),
        ("models", "查看可选模型"),
        ("grouphelp", "查看群管功能说明"),
    ])
}

fn group_admin_commands() -> Vec<BotCommand> {
    commands(&[
        ("start", "开始使用 RmioBot"),
        ("help", "查看使用帮助"),
        ("menu", "打开工具菜单"),
        ("config", "打开群功能面板"),
        ("models", "查看可选模型"),
        ("model", "切换当前会话模型"),
        ("prompt", "查看或设置本群人设"),
        ("markspam", "标记广告消息并训练"),
        ("markham", "纠正广告误判并训练"),
        ("feedspam", "投喂广告文本并训练"),
        ("listspam", "查看近期广告记录"),
        ("listbanuser", "查看当前封禁记录"),
        ("stats", "查看近期违规统计"),
        ("ignore", "忽略被回复的群成员"),
        ("unignore", "取消忽略群成员"),
        ("ignorelist", "查看忽略用户列表"),
        ("allowbot", "允许指定机器人入群"),
        ("unallowbot", "移除机器人白名单"),
        ("listbots", "查看机器人白名单"),
        ("grouphelp", "查看群管功能说明"),
        ("del", "删除被回复的消息"),
        ("warn", "警告指定群成员"),
        ("ban", "封禁指定群成员"),
        ("unban", "解除群成员封禁"),
        ("kick", "移出指定群成员"),
        ("mute", "禁言指定群成员"),
        ("unmute", "解除群成员禁言"),
        ("stickerimport", "导入 Telegram 表情包（/导入表情包）"),
        ("stickerlib", "查看本群表情库（/表情库）"),
        ("stickerclear", "清空本群表情库（/清表情库 confirm）"),
    ])
}

pub async fn handle_command(bot: Bot, msg: Message, state: AppState) -> ResponseResult<()> {
    let text = msg.text().unwrap_or("");
    let chat_id = msg.chat.id.0;
    let command = command_name(text);
    info!(
        chat_id,
        user_id = msg.from.as_ref().map(|user| user.id.0),
        command,
        "收到 Telegram 命令"
    );

    if command == "/menu" {
        let caller_is_group_admin =
            !msg.chat.is_private() && require_group_admin(&bot, &msg).await?;
        let Some(owner) = menu_owner(&msg, caller_is_group_admin) else {
            bot.send_message(msg.chat.id, "无法识别菜单创建者，请重新发送 /menu。")
                .await?;
            return Ok(());
        };
        let context = menu_context(&msg, caller_is_group_admin, &state);
        crate::handlers::menu::send_main_menu(&bot, msg.chat.id, owner, context, &state).await?;
        if let Err(error) = bot.delete_message(msg.chat.id, msg.id).await {
            debug!(
                ?error,
                chat_id = msg.chat.id.0,
                message_id = msg.id.0,
                "删除 /menu 命令消息失败"
            );
        }
        return Ok(());
    }

    if text.starts_with("/start") || text.starts_with("/help") {
        bot.send_message(
            msg.chat.id,
            "RmioBot 已就绪。\n\
            群聊 @我 或回复我即可对话。\n\
            /menu — 打开工具菜单\n\
            /config — 群功能面板\n\
            /models — 查看可选模型\n\
            /model <模型ID> — 切换当前会话模型\n\
            /prompt [人设|reset] — 查看或设置本群人设\n\
            /记忆 — 查看关于你的全局记忆与本群记忆\n\
            /忘记 <关键词> — 删除你自己的相关记忆\n\
            /markspam — 回复广告消息并标记为 spam 训练\n\
            /markham — 回复正常消息训练，或纠正广告记录\n\
            /allowbot /unallowbot /listbots — 机器人白名单管理（仅群管理员）",
        )
        .await?;
        return Ok(());
    }

    if matches!(command, "/grouphelp" | "/modhelp" | "/adminhelp") {
        bot.send_message(msg.chat.id, group_help_text()).await?;
        return Ok(());
    }

    if command_name(text) == "/models" {
        handle_models(&bot, &msg, &state).await?;
        return Ok(());
    }

    if command_name(text) == "/model" {
        handle_model_select(&bot, &msg, &state).await?;
        return Ok(());
    }

    if command_name(text) == "/prompt" {
        handle_prompt(&bot, &msg, &state).await?;
        return Ok(());
    }

    // 接梗（cue）：群友教「听到 A 就接 B」，只在本群生效。
    if command == "/接梗列表" {
        handle_cue_list(&bot, &msg, &state).await?;
        return Ok(());
    }

    if command == "/接梗" {
        handle_cue_add(&bot, &msg, &state).await?;
        return Ok(());
    }

    if command == "/删梗" {
        handle_cue_remove(&bot, &msg, &state).await?;
        return Ok(());
    }

    if command == "/清梗" {
        handle_cue_clear(&bot, &msg, &state).await?;
        return Ok(());
    }

    // 表情包库：导入 / 查看 / 清空，只在本群生效。
    // 中文命令是主入口；ASCII 别名只为能进 Telegram 命令菜单（菜单只允许 a-z0-9_）。
    if matches!(command, "/导入表情包" | "/stickerimport") {
        handle_sticker_import(&bot, &msg, &state).await?;
        return Ok(());
    }

    if matches!(command, "/表情库" | "/stickerlib") {
        handle_sticker_library(&bot, &msg, &state).await?;
        return Ok(());
    }

    if matches!(command, "/清表情库" | "/stickerclear") {
        handle_sticker_clear(&bot, &msg, &state).await?;
        return Ok(());
    }

    // 全局用户记忆：个人事实跨群可见，群内事件留在本会话。
    if command == "/记忆" {
        handle_memory_list(&bot, &msg, &state).await?;
        return Ok(());
    }

    if command == "/忘记" {
        handle_memory_forget(&bot, &msg, &state).await?;
        return Ok(());
    }

    if text.starts_with("/config") {
        if msg.chat.is_private() {
            bot.send_message(msg.chat.id, "⚠️ /config 仅在群组中可用。")
                .await?;
            return Ok(());
        }
        if !require_group_admin(&bot, &msg).await? {
            bot.send_message(msg.chat.id, "❌ 仅群管理员可使用 /config")
                .await?;
            return Ok(());
        }
        let Some(owner) = menu_owner(&msg, true) else {
            bot.send_message(msg.chat.id, "无法识别配置面板创建者，请重新发送 /config。")
                .await?;
            return Ok(());
        };
        let context = menu_context(&msg, true, &state);
        config::send_config_panel(&bot, msg.chat.id, chat_id, owner, context, &state).await?;
        return Ok(());
    }

    if text.starts_with("/markspam") {
        if !require_training_permission(&bot, &msg, &state).await? {
            bot.send_message(msg.chat.id, "❌ 仅群管理员或 owner 可训练广告模型。")
                .await?;
            return Ok(());
        }
        handle_mark(&bot, &msg, &state, true).await?;
        return Ok(());
    }

    if text.starts_with("/markham") {
        if !require_training_permission(&bot, &msg, &state).await? {
            bot.send_message(msg.chat.id, "❌ 仅群管理员或 owner 可训练广告模型。")
                .await?;
            return Ok(());
        }
        handle_mark(&bot, &msg, &state, false).await?;
        return Ok(());
    }

    if command == "/feedspam" {
        if !require_training_permission(&bot, &msg, &state).await? {
            bot.send_message(msg.chat.id, "❌ 仅群管理员或 owner 可投喂广告样本。")
                .await?;
            return Ok(());
        }
        handle_feedspam(&bot, &msg, &state).await?;
        return Ok(());
    }

    if command == "/stats" {
        handle_stats(&bot, &msg, &state).await?;
        return Ok(());
    }

    if command == "/listspam" {
        handle_listspam(&bot, &msg, &state).await?;
        return Ok(());
    }

    if command == "/listbanuser" {
        handle_listbanuser(&bot, &msg, &state).await?;
        return Ok(());
    }

    if command == "/ignorelist" {
        handle_ignorelist(&bot, &msg, &state).await?;
        return Ok(());
    }

    if matches!(command, "/ignore" | "/unignore") {
        handle_ignore(&bot, &msg, &state, command == "/ignore").await?;
        return Ok(());
    }

    if text.starts_with("/allowbot") {
        handle_allowbot(&bot, &msg, &state, true).await?;
        return Ok(());
    }

    if text.starts_with("/unallowbot") {
        handle_allowbot(&bot, &msg, &state, false).await?;
        return Ok(());
    }

    if text.starts_with("/listbots") {
        handle_listbots(&bot, &msg, &state).await?;
        return Ok(());
    }

    if text.starts_with("/reload") {
        handle_reload(&bot, &msg, &state).await?;
        return Ok(());
    }

    if let Some(action) = crate::handlers::moderation::ModAction::from_command(text) {
        crate::handlers::moderation::handle_moderation(&bot, &msg, &state, action).await?;
        return Ok(());
    }

    warn!(chat_id, command, "收到未实现的 Telegram 命令");
    bot.send_message(
        msg.chat.id,
        format!("⚠️ 暂不支持命令 {command}。请使用 /menu 或 /help 查看可用功能。"),
    )
    .await?;
    Ok(())
}

fn command_name(text: &str) -> &str {
    text.split_whitespace()
        .next()
        .unwrap_or("")
        .split('@')
        .next()
        .unwrap_or("")
}

fn group_help_text() -> &'static str {
    "📋 RmioBot 群管说明\n\n\
     群管理员可用：\n\
     • /config — 群功能开关\n\
     • /del — 删除被回复消息\n\
     • /warn — 警告被回复用户\n\
     • /ban /unban /kick — 封禁、解封或移出用户\n\
     • /mute [时长] /unmute — 禁言或解除禁言\n\
     • /markspam — 回复广告消息：标记、训练并删除\n\
     • /markham — 回复正常消息训练，或 /markham <记录编号> 纠正误判\n\
     • /feedspam <正文> — 投喂广告样本\n\
     • /listspam /listbanuser — 广告与封禁记录\n\
     • /stats [天数] — 违规统计（1–30 天）\n\
     • /ignore /unignore /ignorelist — 忽略用户管理\n\
     • /allowbot /unallowbot /listbots — 机器人白名单\n\
     • /接梗 触发语 → 接法 — 教我一个梗（本群生效一年）\n\
     • /接梗列表 /删梗 <id> /清梗 — 管理本群接梗\\n\\
     • /导入表情包 <包名或链接> — 把 Telegram 表情包收进本群表情库\\n\\
     • /表情库 — 查看表情库数量、来源与最近使用\\n\\
     • /清表情库 confirm — 清空本群表情库（需 confirm）\\n\\n\\
     所有人可用：/记忆 查看自己的记忆，/忘记 <关键词> 删除相关条目。\n\n\
     时长支持 30s、10m、2h、1d；群管命令也可附带数字 user_id。\n\
     机器人需要群管理员以及删除消息、封禁用户权限。"
}

async fn handle_models(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    let current = state
        .sessions
        .selected_model(msg.chat.id.0)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| state.config.agent.default_model.clone());
    let lines = if state.config.agent.models.is_empty() {
        vec![format!("• {}（默认）", state.config.agent.default_model)]
    } else {
        state
            .config
            .agent
            .models
            .iter()
            .map(|model| {
                let marker = if model.id == current {
                    " ← 当前"
                } else {
                    ""
                };
                let label = if model.label.trim().is_empty() {
                    model.id.as_str()
                } else {
                    model.label.as_str()
                };
                format!("• {label}\n  `{}`{marker}", model.id)
            })
            .collect()
    };
    bot.send_message(
        msg.chat.id,
        format!(
            "当前模型：`{current}`\n\n可选模型：\n{}\n\nProvider 状态：\n{}\n\n使用 /model <模型ID> 切换。",
            lines.join("\n"),
            provider_health_text(state).await
        ),
    )
    .await?;
    Ok(())
}

pub(crate) async fn provider_health_text(state: &AppState) -> String {
    let snapshots = state.llm.provider_health_snapshots().await;
    if snapshots.is_empty() {
        return "⚪ 未配置".to_string();
    }
    snapshots
        .into_iter()
        .map(|(name, _priority, health)| match health {
            ProviderHealthSnapshot::Healthy => format!("🟢 {name}：正常"),
            ProviderHealthSnapshot::Cooling { remaining } => {
                format!("🟡 {name}：冷却 {} 秒", remaining.as_secs().max(1))
            }
            ProviderHealthSnapshot::HalfOpen {
                probe_in_flight: true,
            } => format!("🟠 {name}：恢复探测中"),
            ProviderHealthSnapshot::HalfOpen {
                probe_in_flight: false,
            } => format!("🟠 {name}：等待恢复探测"),
            ProviderHealthSnapshot::Disabled => format!("🔴 {name}：已禁用"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn handle_model_select(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !msg.chat.is_private() && !require_group_admin(bot, msg).await? {
        bot.send_message(msg.chat.id, "❌ 群聊中仅管理员可切换模型。")
            .await?;
        return Ok(());
    }
    let selected = msg
        .text()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .unwrap_or("");
    if selected.is_empty() {
        bot.send_message(msg.chat.id, "用法：/model <模型ID>；可先用 /models 查看。")
            .await?;
        return Ok(());
    }
    let allowed = selected == state.config.agent.default_model
        || state
            .config
            .agent
            .models
            .iter()
            .any(|model| model.id == selected);
    if !allowed {
        bot.send_message(msg.chat.id, "❌ 模型不在允许列表中，请使用 /models 查看。")
            .await?;
        return Ok(());
    }
    if let Err(error) = state
        .sessions
        .set_selected_model(msg.chat.id.0, selected)
        .await
    {
        warn!(?error, "保存模型选择失败");
        bot.send_message(msg.chat.id, "⚠️ 模型切换保存失败。")
            .await?;
        return Ok(());
    }
    bot.send_message(msg.chat.id, format!("✅ 当前会话已切换到 `{selected}`。"))
        .await?;
    Ok(())
}

async fn handle_prompt(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if msg.chat.is_private() {
        bot.send_message(msg.chat.id, "⚠️ /prompt 当前仅用于设置群级人设。")
            .await?;
        return Ok(());
    }
    let args = msg
        .text()
        .unwrap_or("")
        .split_once(char::is_whitespace)
        .map(|(_, args)| args.trim())
        .unwrap_or("");
    if args.is_empty() {
        let current = state
            .sessions
            .system_prompt(msg.chat.id.0)
            .await
            .ok()
            .flatten();
        let text = current
            .map(|prompt| format!("本群当前人设：\n{prompt}"))
            .unwrap_or_else(|| "本群当前使用默认人设。".to_string());
        bot.send_message(msg.chat.id, text).await?;
        return Ok(());
    }
    if !require_group_admin(bot, msg).await? {
        bot.send_message(msg.chat.id, "❌ 仅群管理员可修改本群人设。")
            .await?;
        return Ok(());
    }
    let prompt = if matches!(args.to_ascii_lowercase().as_str(), "reset" | "default")
        || matches!(args, "清空" | "默认")
    {
        ""
    } else {
        args
    };
    let max_chars = state.config.agent.session_prompt_max_chars;
    if prompt.chars().count() > max_chars {
        bot.send_message(msg.chat.id, format!("❌ 群人设不能超过 {max_chars} 字。"))
            .await?;
        return Ok(());
    }
    match state
        .sessions
        .set_system_prompt(msg.chat.id.0, prompt)
        .await
    {
        Ok(()) if prompt.is_empty() => {
            bot.send_message(msg.chat.id, "✅ 已恢复默认人设。").await?;
        }
        Ok(()) => {
            bot.send_message(msg.chat.id, "✅ 本群人设已更新。").await?;
        }
        Err(error) => {
            warn!(?error, "保存群人设失败");
            bot.send_message(msg.chat.id, "⚠️ 群人设保存失败。").await?;
        }
    }
    Ok(())
}

/// owner `/reload`：校验配置文件可重新加载（热重载子集，回报校验结果）。
async fn handle_reload(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    let uid = msg.from.as_ref().map(|u| u.id.0 as i64).unwrap_or(0);
    if !state.config.owners.contains(&uid) {
        bot.send_message(msg.chat.id, "❌ 仅 owner 可使用 /reload。")
            .await?;
        return Ok(());
    }
    let reloaded = match rmiobot_config::AppConfig::load() {
        Ok(c) => c.validate().map_err(|e| anyhow::anyhow!(e)),
        Err(e) => Err(anyhow::anyhow!(e)),
    };
    match reloaded {
        Ok(_) => {
            bot.send_message(
                msg.chat.id,
                "✅ 配置校验通过。注：当前为校验式重载，运行时热替换将于后续版本接入。",
            )
            .await?;
        }
        Err(e) => {
            warn!(?e, "/reload 校验失败");
            bot.send_message(msg.chat.id, format!("⚠️ 配置校验失败：{e}"))
                .await?;
        }
    }
    Ok(())
}

/// 校验发起者是否为群管理员（owner 或 administrator）。私聊直接放行。
pub(crate) async fn require_group_admin(bot: &Bot, msg: &Message) -> ResponseResult<bool> {
    if msg.chat.is_private() {
        return Ok(true);
    }
    if is_anonymous_group_admin(msg) {
        return Ok(true);
    }
    let Some(user) = msg.from.as_ref() else {
        return Ok(false);
    };
    match bot.get_chat_member(msg.chat.id, user.id).await {
        Ok(member) => Ok(member.kind.is_administrator() || member.kind.is_owner()),
        Err(e) => {
            warn!(?e, "get_chat_member 失败");
            Ok(false)
        }
    }
}

/// Telegram 匿名管理员以群身份发言时，`from` 是 GroupAnonymousBot，
/// `sender_chat` 才是授权主体。只接受 sender_chat 与当前群完全相同，
/// 避免把关联频道或转发来源误判为群管理员。
fn is_anonymous_group_admin(msg: &Message) -> bool {
    if msg.chat.is_private() {
        return false;
    }
    if let Some(sender_chat) = msg.sender_chat.as_ref() {
        return sender_chat.id == msg.chat.id;
    }
    msg.from.as_ref().is_some_and(|user| {
        user.is_bot
            && matches!(
                user.id.0,
                TELEGRAM_CHANNEL_BOT_ID | TELEGRAM_GROUP_ANONYMOUS_BOT_ID
            )
    })
}

fn menu_owner(
    msg: &Message,
    caller_is_group_admin: bool,
) -> Option<crate::menu_session::MenuOwner> {
    if !msg.chat.is_private() && caller_is_group_admin {
        return Some(crate::menu_session::MenuOwner::GroupAdministrators);
    }
    msg.from
        .as_ref()
        .map(|user| crate::menu_session::MenuOwner::User(user.id))
}

fn menu_context(
    msg: &Message,
    opener_is_group_admin: bool,
    state: &AppState,
) -> crate::menu_session::MenuContext {
    let opener_is_owner = msg
        .from
        .as_ref()
        .is_some_and(|user| state.config.owners.contains(&(user.id.0 as i64)));
    let target = msg.reply_to_message().and_then(|reply| {
        reply
            .from
            .as_ref()
            .map(|user| crate::menu_session::MenuTarget {
                user_id: user.id,
                label: user
                    .username
                    .as_ref()
                    .map(|username| format!("@{username}"))
                    .unwrap_or_else(|| user.full_name()),
                message_id: reply.id,
                is_bot: user.is_bot,
                text: reply
                    .text()
                    .or_else(|| reply.caption())
                    .unwrap_or("")
                    .chars()
                    .take(4000)
                    .collect(),
            })
    });
    crate::menu_session::MenuContext {
        is_group: !msg.chat.is_private(),
        opener_is_group_admin,
        opener_is_owner,
        target,
    }
}

pub(crate) async fn require_group_admin_user(
    bot: &Bot,
    chat_id: ChatId,
    user_id: UserId,
) -> ResponseResult<bool> {
    match bot.get_chat_member(chat_id, user_id).await {
        Ok(member) => Ok(member.kind.is_administrator() || member.kind.is_owner()),
        Err(error) => {
            warn!(
                ?error,
                chat_id = chat_id.0,
                user_id = user_id.0,
                "查询群管理员权限失败"
            );
            Ok(false)
        }
    }
}

async fn require_training_permission(
    bot: &Bot,
    msg: &Message,
    state: &AppState,
) -> ResponseResult<bool> {
    if is_anonymous_group_admin(msg) {
        return Ok(true);
    }
    let Some(user) = msg.from.as_ref() else {
        return Ok(false);
    };
    if state.config.owners.contains(&(user.id.0 as i64)) {
        return Ok(true);
    }
    if msg.chat.is_private() {
        return Ok(false);
    }
    require_group_admin(bot, msg).await
}

/// 解析机器人目标：优先取回复消息的发送者，其次解析命令参数中的数字 bot_id。
fn resolve_bot_target(msg: &Message) -> Option<(i64, String)> {
    if let Some(reply) = msg.reply_to_message() {
        if let Some(u) = reply.from.as_ref() {
            if u.is_bot {
                let name = u
                    .username
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| u.first_name.clone());
                return Some((u.id.0 as i64, name));
            }
        }
    }
    let text = msg.text().unwrap_or("");
    let arg = text.split_whitespace().nth(1)?;
    let id: i64 = arg.trim_start_matches('@').parse().ok()?;
    Some((id, id.to_string()))
}

async fn handle_allowbot(
    bot: &Bot,
    msg: &Message,
    state: &AppState,
    add: bool,
) -> ResponseResult<()> {
    if msg.chat.is_private() {
        bot.send_message(msg.chat.id, "⚠️ 该命令仅在群组中可用。")
            .await?;
        return Ok(());
    }
    if !require_group_admin(bot, msg).await? {
        let cmd = if add { "/allowbot" } else { "/unallowbot" };
        bot.send_message(msg.chat.id, format!("❌ 仅群管理员可使用 {cmd}"))
            .await?;
        return Ok(());
    }

    let Some((bot_id, username)) = resolve_bot_target(msg) else {
        let cmd = if add { "/allowbot" } else { "/unallowbot" };
        bot.send_message(
            msg.chat.id,
            format!("用法：回复某机器人的消息后 {cmd}，或 {cmd} <bot_id>"),
        )
        .await?;
        return Ok(());
    };

    let chat_id = msg.chat.id.0;
    let added_by = msg.from.as_ref().map(|u| u.id.0 as i64).unwrap_or(0);

    if add {
        match state
            .bot_guard
            .add_whitelist(chat_id, bot_id, &username, added_by)
            .await
        {
            Ok(()) => {
                rmiobot_pipeline::bot_guard::cancel_if_pending(
                    &state.bot_guard,
                    chat_id,
                    bot_id,
                    rmiobot_storage::STATUS_CLEARED,
                )
                .await
                .ok();
                bot.send_message(
                    msg.chat.id,
                    format!("✅ 已将机器人 {username}（{bot_id}）加入本群白名单，不再自动禁言。"),
                )
                .await?;
            }
            Err(e) => {
                warn!(?e, "add_whitelist 失败");
                bot.send_message(msg.chat.id, "保存失败，请稍后再试。")
                    .await?;
            }
        }
    } else {
        match state.bot_guard.remove_whitelist(chat_id, bot_id).await {
            Ok(true) => {
                bot.send_message(msg.chat.id, format!("✅ 已将机器人 {bot_id} 移出白名单。"))
                    .await?;
            }
            Ok(false) => {
                bot.send_message(msg.chat.id, format!("ℹ️ 机器人 {bot_id} 不在白名单中。"))
                    .await?;
            }
            Err(e) => {
                warn!(?e, "remove_whitelist 失败");
                bot.send_message(msg.chat.id, "操作失败，请稍后再试。")
                    .await?;
            }
        }
    }
    Ok(())
}

async fn handle_listbots(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if msg.chat.is_private() {
        bot.send_message(msg.chat.id, "⚠️ 该命令仅在群组中可用。")
            .await?;
        return Ok(());
    }
    if !require_group_admin(bot, msg).await? {
        bot.send_message(msg.chat.id, "❌ 仅群管理员可使用 /listbots")
            .await?;
        return Ok(());
    }

    let chat_id = msg.chat.id.0;
    let text = crate::handlers::bot_guard::format_listbots(state, chat_id).await;
    bot.send_message(msg.chat.id, text).await?;
    Ok(())
}

async fn handle_mark(
    bot: &Bot,
    msg: &Message,
    state: &AppState,
    is_spam: bool,
) -> ResponseResult<()> {
    if !is_spam {
        let record_id = msg
            .text()
            .unwrap_or("")
            .split_whitespace()
            .nth(1)
            .and_then(|raw| raw.parse::<i64>().ok());
        if let Some(record_id) = record_id {
            let chat_id = msg.chat.id.0;
            match state.bayes.mark_spam_record_ham(record_id, chat_id).await {
                Ok(Some(text)) => {
                    let user_id = msg.from.as_ref().map(|user| user.id.0 as i64);
                    match state.bayes.train_ham(&text, Some(chat_id), user_id).await {
                        Ok(()) => {
                            bot.send_message(
                                msg.chat.id,
                                format!("✅ 已将广告记录 #{record_id} 纠正为正常并重新训练。"),
                            )
                            .await?;
                        }
                        Err(error) => {
                            warn!(?error, record_id, "广告记录纠错训练失败");
                            bot.send_message(msg.chat.id, "⚠️ 记录已纠正，但模型训练失败。")
                                .await?;
                        }
                    }
                }
                Ok(None) => {
                    bot.send_message(msg.chat.id, "⚠️ 未找到该编号的本群广告记录。")
                        .await?;
                }
                Err(error) => {
                    warn!(?error, record_id, "广告记录纠错失败");
                    bot.send_message(msg.chat.id, "⚠️ 广告记录纠错失败，请稍后重试。")
                        .await?;
                }
            }
            return Ok(());
        }
    }

    let Some(reply) = msg.reply_to_message() else {
        let usage = if is_spam {
            "请回复要标记的消息。"
        } else {
            "请回复要标记的消息；也可以使用 /markham <广告记录编号> 纠正误判。"
        };
        bot.send_message(msg.chat.id, usage).await?;
        return Ok(());
    };
    let target_text = reply
        .text()
        .or_else(|| reply.caption())
        .unwrap_or("")
        .trim()
        .to_string();
    if target_text.is_empty() {
        bot.send_message(msg.chat.id, "目标消息无文本。").await?;
        return Ok(());
    }

    let chat_id = msg.chat.id.0;
    let user_id = msg.from.as_ref().map(|u| u.id.0 as i64);

    let train_result = if is_spam {
        state
            .bayes
            .train_spam(&target_text, Some(chat_id), user_id)
            .await
    } else {
        state
            .bayes
            .train_ham(&target_text, Some(chat_id), user_id)
            .await
    };

    match train_result {
        Ok(()) => {
            if is_spam {
                let target_user = reply.from.as_ref();
                if let Err(error) = state
                    .bayes
                    .record_spam(
                        chat_id,
                        Some(reply.id.0),
                        target_user.map(|user| user.id.0 as i64),
                        target_user
                            .and_then(|user| user.username.as_deref())
                            .unwrap_or(""),
                        &target_text,
                        1.0,
                        rmiobot_storage::SPAM_LABEL_SPAM,
                        "markspam",
                        "train",
                    )
                    .await
                {
                    warn!(?error, "管理员广告记录保存失败");
                }
                if let Some(target_user) = target_user {
                    let _ = state
                        .moderation
                        .record_violation(
                            chat_id,
                            target_user.id.0 as i64,
                            target_user.username.as_deref().unwrap_or(""),
                            &target_text,
                            "spam",
                            "markspam",
                        )
                        .await;
                }
                if let Err(error) = bot.delete_message(msg.chat.id, reply.id).await {
                    warn!(
                        ?error,
                        message_id = reply.id.0,
                        "管理员标记广告后删除原消息失败"
                    );
                }
            }
            let label = if is_spam { "spam" } else { "ham" };
            let suffix = if is_spam {
                "，并已尝试删除原消息"
            } else {
                ""
            };
            bot.send_message(
                msg.chat.id,
                format!("已标记为 {label} 并训练模型{suffix}。"),
            )
            .await?;
        }
        Err(e) => {
            warn!(?e, "bayes 训练失败");
            bot.send_message(msg.chat.id, format!("训练失败: {e}"))
                .await?;
        }
    }
    Ok(())
}

async fn handle_feedspam(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    let sample = msg
        .text()
        .unwrap_or("")
        .split_once(char::is_whitespace)
        .map(|(_, sample)| sample.trim())
        .unwrap_or("");
    if sample.is_empty() {
        bot.send_message(msg.chat.id, "用法：/feedspam <广告正文>")
            .await?;
        return Ok(());
    }
    if sample.chars().count() > 4000 {
        bot.send_message(msg.chat.id, "❌ 广告样本不能超过 4000 字。")
            .await?;
        return Ok(());
    }

    let chat_id = (!msg.chat.is_private()).then_some(msg.chat.id.0);
    let user_id = msg.from.as_ref().map(|user| user.id.0 as i64);
    match state.bayes.train_spam(sample, chat_id, user_id).await {
        Ok(()) => {
            if let Err(error) = state
                .bayes
                .record_spam(
                    msg.chat.id.0,
                    Some(msg.id.0),
                    user_id,
                    msg.from
                        .as_ref()
                        .and_then(|user| user.username.as_deref())
                        .unwrap_or(""),
                    sample,
                    1.0,
                    rmiobot_storage::SPAM_LABEL_SPAM,
                    "feedspam",
                    "train",
                )
                .await
            {
                warn!(?error, "投喂广告记录保存失败");
            }
            bot.send_message(msg.chat.id, "✅ 已投喂广告样本并完成训练。")
                .await?;
        }
        Err(error) => {
            warn!(?error, "投喂广告样本失败");
            bot.send_message(msg.chat.id, "⚠️ 广告样本训练失败，请稍后再试。")
                .await?;
        }
    }
    Ok(())
}

/// `/接梗 触发语 → 接法`：教一条群内约定。
async fn handle_cue_add(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !require_group_command_admin(bot, msg, "/接梗").await? {
        return Ok(());
    }
    let text = msg.text().unwrap_or("");
    let rest = text
        .split_once(char::is_whitespace)
        .map(|(_, rest)| rest.trim())
        .unwrap_or("");
    let (trigger, reply) = match crate::cue::parse_cue_body(rest) {
        Ok(parsed) => parsed,
        Err(hint) => {
            bot.send_message(
                msg.chat.id,
                format!("⚠️ {hint}\n例：/接梗 下雨了 → 带伞了吗猪"),
            )
            .await?;
            return Ok(());
        }
    };
    let by = msg.from.as_ref().map(|user| user.id.0 as i64).unwrap_or(0);
    match state.cues.add(msg.chat.id.0, &trigger, &reply, by).await {
        Ok(id) => {
            bot.send_message(
                msg.chat.id,
                format!("✅ 记住了 #{id}：听到「{trigger}」就接「{reply}」。"),
            )
            .await?;
        }
        Err(error) => {
            warn!(?error, chat_id = msg.chat.id.0, "新增接梗失败");
            bot.send_message(msg.chat.id, format!("⚠️ 没记住：{error}"))
                .await?;
        }
    }
    Ok(())
}

/// `/接梗列表`：列出本群约定与命中次数。
async fn handle_cue_list(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !require_group_command_admin(bot, msg, "/接梗列表").await? {
        return Ok(());
    }
    match state.cues.list(msg.chat.id.0).await {
        Ok(cues) => {
            bot.send_message(msg.chat.id, crate::cue::render_cue_list(&cues))
                .await?;
        }
        Err(error) => {
            warn!(?error, chat_id = msg.chat.id.0, "查询接梗列表失败");
            bot.send_message(msg.chat.id, "⚠️ 接梗列表查询失败，请稍后再试。")
                .await?;
        }
    }
    Ok(())
}

/// `/删梗 <id>`：删除本群一条约定。
async fn handle_cue_remove(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !require_group_command_admin(bot, msg, "/删梗").await? {
        return Ok(());
    }
    let id = msg
        .text()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .and_then(|raw| raw.trim_start_matches('#').parse::<i64>().ok());
    let Some(id) = id else {
        bot.send_message(msg.chat.id, "用法：/删梗 <id>（id 见 /接梗列表）")
            .await?;
        return Ok(());
    };
    match state.cues.remove(msg.chat.id.0, id).await {
        Ok(true) => {
            bot.send_message(msg.chat.id, format!("✅ 已删除接梗 #{id}。"))
                .await?;
        }
        Ok(false) => {
            bot.send_message(
                msg.chat.id,
                format!("⚠️ 本群没有接梗 #{id}（可能已过期，用 /接梗列表 查看）。"),
            )
            .await?;
        }
        Err(error) => {
            warn!(?error, chat_id = msg.chat.id.0, cue_id = id, "删除接梗失败");
            bot.send_message(msg.chat.id, "⚠️ 删除失败，请稍后再试。")
                .await?;
        }
    }
    Ok(())
}

/// `/清梗`：清空本群约定。
async fn handle_cue_clear(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !require_group_command_admin(bot, msg, "/清梗").await? {
        return Ok(());
    }
    match state.cues.clear(msg.chat.id.0).await {
        Ok(0) => {
            bot.send_message(msg.chat.id, "📭 本群没有接梗可清。")
                .await?;
        }
        Ok(removed) => {
            bot.send_message(msg.chat.id, format!("🧹 已清空本群 {removed} 条接梗。"))
                .await?;
        }
        Err(error) => {
            warn!(?error, chat_id = msg.chat.id.0, "清空接梗失败");
            bot.send_message(msg.chat.id, "⚠️ 清空失败，请稍后再试。")
                .await?;
        }
    }
    Ok(())
}

/// `/导入表情包 <包名或链接>`：把 Telegram 表情包收进本群表情库。
///
/// 下载 + 编码可能要几十秒，放进后台任务跑，避免堵住 dispatcher。
async fn handle_sticker_import(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !require_group_command_admin(bot, msg, "/导入表情包").await? {
        return Ok(());
    }
    if !state.config.sticker.enabled {
        bot.send_message(
            msg.chat.id,
            "⚠️ 表情包功能已关闭（[sticker].enabled=false），开启后才能导入。",
        )
        .await?;
        return Ok(());
    }
    let rest = msg
        .text()
        .unwrap_or("")
        .split_once(char::is_whitespace)
        .map(|(_, rest)| rest.trim())
        .unwrap_or("");
    if rest.is_empty() {
        bot.send_message(
            msg.chat.id,
            "用法：/导入表情包 <包名或 t.me 链接>\n例：/导入表情包 CatHappy\n或：/导入表情包 https://t.me/addstickers/CatHappy",
        )
        .await?;
        return Ok(());
    }

    bot.send_message(
        msg.chat.id,
        "⏳ 正在导入表情包：需要逐张下载并编码，完成后在这里回执。",
    )
    .await?;

    let bot = bot.clone();
    let state = state.clone();
    let chat_id = msg.chat.id;
    let input = rest.to_string();
    tokio::spawn(async move {
        match crate::sticker::import_sticker_set(&bot, &state, chat_id.0, &input).await {
            Ok(report) => {
                if let Err(error) = bot.send_message(chat_id, report).await {
                    warn!(?error, "发送表情包导入回执失败");
                }
            }
            Err(error) => {
                warn!(chat_id = chat_id.0, %error, "导入表情包失败");
                if let Err(send_error) = bot
                    .send_message(chat_id, format!("⚠️ 导入失败：{error}"))
                    .await
                {
                    warn!(?send_error, "发送表情包导入失败回执失败");
                }
            }
        }
    });
    Ok(())
}

/// `/表情库`：本群表情库数量、来源分布与最近 5 张（只报数字/时间，不发表情）。
async fn handle_sticker_library(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !require_group_command_admin(bot, msg, "/表情库").await? {
        return Ok(());
    }
    match state.media_learning.library_stats(msg.chat.id.0).await {
        Ok(stats) => {
            bot.send_message(msg.chat.id, crate::sticker::render_library_stats(&stats))
                .await?;
        }
        Err(error) => {
            warn!(?error, chat_id = msg.chat.id.0, "查询表情库失败");
            bot.send_message(msg.chat.id, "⚠️ 表情库查询失败，请稍后再试。")
                .await?;
        }
    }
    Ok(())
}

/// `/清表情库 confirm`：清空本群表情库，必须显式带 `confirm`。
async fn handle_sticker_clear(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !require_group_command_admin(bot, msg, "/清表情库").await? {
        return Ok(());
    }
    let confirmed = msg
        .text()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .map(|arg| arg.eq_ignore_ascii_case("confirm"))
        .unwrap_or(false);
    if !confirmed {
        bot.send_message(
            msg.chat.id,
            "⚠️ 这会删除本群全部表情包（不可恢复）。\n要确认请发 /清表情库 confirm",
        )
        .await?;
        return Ok(());
    }
    match state.media_learning.clear_library(msg.chat.id.0).await {
        Ok(0) => {
            bot.send_message(msg.chat.id, "📭 本群表情库本来就是空的。")
                .await?;
        }
        Ok(removed) => {
            bot.send_message(msg.chat.id, format!("🧹 已清空本群表情库（{removed} 张）。"))
                .await?;
        }
        Err(error) => {
            warn!(?error, chat_id = msg.chat.id.0, "清空表情库失败");
            bot.send_message(msg.chat.id, "⚠️ 清空失败，请稍后再试。")
                .await?;
        }
    }
    Ok(())
}

/// `/记忆` 单次展示的每个范围条数上限（避免回执超过 Telegram 4096 字符）。
const MEMORY_LIST_LIMIT: u32 = 20;
/// 回执字符上限，留出 Telegram 的余量。
const MEMORY_REPLY_MAX_CHARS: usize = 3500;

/// `/记忆`：列出「关于你的全局记忆」（跨群）+「本群记忆」，标明范围与日期。
async fn handle_memory_list(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    let Some(user_id) = msg.from.as_ref().map(|user| user.id.0 as i64) else {
        bot.send_message(msg.chat.id, "⚠️ 无法识别你的身份，请稍后再试。")
            .await?;
        return Ok(());
    };
    match state
        .personal_memories
        .list_for_user(user_id, msg.chat.id.0, MEMORY_LIST_LIMIT)
        .await
    {
        Ok(listing) => {
            let reply = render_memory_listing(&listing, msg.chat.is_private());
            bot.send_message(msg.chat.id, reply).await?;
        }
        Err(error) => {
            warn!(?error, user_id, chat_id = msg.chat.id.0, "查询记忆清单失败");
            bot.send_message(msg.chat.id, "⚠️ 记忆查询失败，请稍后再试。")
                .await?;
        }
    }
    Ok(())
}

/// `/忘记 <关键词>`：删除自己命中的全局条目 + 本群条目（别的群与别人不受影响）。
async fn handle_memory_forget(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    let keyword = msg
        .text()
        .unwrap_or("")
        .split_whitespace()
        .skip(1)
        .collect::<Vec<_>>()
        .join(" ");
    let keyword = keyword.trim();
    if keyword.is_empty() {
        bot.send_message(
            msg.chat.id,
            "用法：/忘记 <关键词>\n例：/忘记 花生（会删除你自己的全局条目和本群条目）",
        )
        .await?;
        return Ok(());
    }
    let Some(user_id) = msg.from.as_ref().map(|user| user.id.0 as i64) else {
        bot.send_message(msg.chat.id, "⚠️ 无法识别你的身份，请稍后再试。")
            .await?;
        return Ok(());
    };
    match state
        .personal_memories
        .forget_matching(user_id, msg.chat.id.0, keyword)
        .await
    {
        Ok(report) if report.total() == 0 => {
            bot.send_message(
                msg.chat.id,
                format!("📭 没找到包含「{keyword}」的记忆，可以用 /记忆 看看记了什么。"),
            )
            .await?;
        }
        Ok(report) => {
            bot.send_message(
                msg.chat.id,
                format!(
                    "🧹 已忘记「{keyword}」相关 {} 条：全局 {} 条、本会话 {} 条。",
                    report.total(),
                    report.global_removed,
                    report.session_removed
                ),
            )
            .await?;
        }
        Err(error) => {
            warn!(?error, user_id, chat_id = msg.chat.id.0, "删除记忆失败");
            bot.send_message(msg.chat.id, "⚠️ 删除失败，请稍后再试。")
                .await?;
        }
    }
    Ok(())
}

/// 记忆类别 → 中文短标签。
fn memory_kind_label(kind: &str) -> &str {
    match kind {
        "identity" => "身份",
        "preference" => "偏好",
        "interest" => "兴趣",
        "communication" => "表达习惯",
        "project" => "工作/项目",
        "relationship" => "关系",
        "location" => "地点",
        "habit" => "习惯",
        "goal" => "计划",
        "skill" => "技能",
        other => other,
    }
}

/// `updated_at` 只留日期部分（YYYY-MM-DD），回执更干净。
fn memory_date(updated_at: &str) -> &str {
    updated_at.get(..10).unwrap_or(updated_at)
}

/// 渲染 `/记忆` 回执：范围、类别、内容、日期都必须写清楚。
fn render_memory_listing(
    listing: &rmiobot_storage::PersonalMemoryListing,
    is_private: bool,
) -> String {
    if listing.global.is_empty() && listing.session.is_empty() {
        return "📭 我还没有关于你的记忆。".to_string();
    }
    let mut lines: Vec<String> = Vec::new();
    if !listing.global.is_empty() {
        lines.push(format!(
            "🧠 关于你的全局记忆（跨群可见，共 {} 条）",
            listing.global.len()
        ));
        lines.extend(
            listing
                .global
                .iter()
                .map(|item| format_memory_item(item)),
        );
    }
    let scope_label = if is_private {
        "本会话记忆"
    } else {
        "本群记忆"
    };
    if !listing.session.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(format!(
            "🏠 {scope_label}（只在这里可见，共 {} 条）",
            listing.session.len()
        ));
        lines.extend(
            listing
                .session
                .iter()
                .map(|item| format_memory_item(item)),
        );
    }
    lines.push(String::new());
    lines.push("用 /忘记 <关键词> 可以删掉相关条目。".to_string());
    let text = lines.join("\n");
    text.chars().take(MEMORY_REPLY_MAX_CHARS).collect()
}

fn format_memory_item(item: &rmiobot_storage::PersonalMemoryListItem) -> String {
    format!(
        "• [{}] {} · {}",
        memory_kind_label(&item.kind),
        item.content,
        memory_date(&item.updated_at)
    )
}

async fn require_group_command_admin(
    bot: &Bot,
    msg: &Message,
    command: &str,
) -> ResponseResult<bool> {
    if msg.chat.is_private() {
        bot.send_message(msg.chat.id, format!("⚠️ {command} 仅在群组中可用。"))
            .await?;
        return Ok(false);
    }
    if !require_group_admin(bot, msg).await? {
        bot.send_message(msg.chat.id, format!("❌ 仅群管理员可使用 {command}。"))
            .await?;
        return Ok(false);
    }
    Ok(true)
}

async fn handle_stats(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !require_group_command_admin(bot, msg, "/stats").await? {
        return Ok(());
    }
    let days = msg
        .text()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .and_then(|raw| raw.parse::<u32>().ok())
        .unwrap_or(7)
        .clamp(1, 30);
    match state.moderation.violation_stats(msg.chat.id.0, days).await {
        Ok(stats) => {
            bot.send_message(
                msg.chat.id,
                format!(
                    "📊 违规统计（最近 {days} 天）\n\n\
                     总违规：{}\n广告：{}\n诈骗：{}\n色情：{}\n赌博：{}\n其他/手动：{}",
                    stats.total, stats.spam, stats.scam, stats.porno, stats.gambling, stats.other
                ),
            )
            .await?;
        }
        Err(error) => {
            warn!(?error, "查询违规统计失败");
            bot.send_message(msg.chat.id, "⚠️ 违规统计查询失败，请稍后重试。")
                .await?;
        }
    }
    Ok(())
}

async fn handle_listspam(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !require_group_command_admin(bot, msg, "/listspam").await? {
        return Ok(());
    }
    let limit = msg
        .text()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .and_then(|raw| raw.parse::<u32>().ok())
        .unwrap_or(10)
        .clamp(1, 20);
    match state.bayes.list_spam(msg.chat.id.0, limit).await {
        Ok(records) if records.is_empty() => {
            bot.send_message(msg.chat.id, "📭 本群暂无广告记录。")
                .await?;
        }
        Ok(records) => {
            let mut lines = vec![format!("📋 近期广告记录（{} 条）", records.len())];
            for record in records {
                let normalized = record
                    .message_text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let preview: String = normalized.chars().take(90).collect();
                let who = if record.username.trim().is_empty() {
                    record
                        .user_id
                        .map(|id| format!("uid:{id}"))
                        .unwrap_or_else(|| "未知用户".into())
                } else {
                    format!("@{}", record.username.trim_start_matches('@'))
                };
                lines.push(format!(
                    "\n#{} · p={:.2} · {} · {}\n{}",
                    record.id, record.p_spam, record.source, who, preview
                ));
            }
            lines.push("\n误判纠正：/markham <编号>（或回复正常消息后使用 /markham）".into());
            bot.send_message(msg.chat.id, lines.join("\n")).await?;
        }
        Err(error) => {
            warn!(?error, "查询广告记录失败");
            bot.send_message(msg.chat.id, "⚠️ 广告记录查询失败，请稍后重试。")
                .await?;
        }
    }
    Ok(())
}

async fn handle_listbanuser(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !require_group_command_admin(bot, msg, "/listbanuser").await? {
        return Ok(());
    }
    match state.moderation.list_active_bans(msg.chat.id.0).await {
        Ok(records) if records.is_empty() => {
            bot.send_message(msg.chat.id, "📭 本群暂无有效封禁记录。")
                .await?;
        }
        Ok(records) => {
            let mut lines = vec![format!("🚫 当前封禁记录（{} 条）", records.len())];
            for record in records.into_iter().take(30) {
                let who = if record.username.trim().is_empty() {
                    record.user_id.to_string()
                } else {
                    record.username
                };
                let reason = if record.reason.trim().is_empty() {
                    "未填写原因"
                } else {
                    record.reason.as_str()
                };
                lines.push(format!(
                    "• {who}（{}）— {} [{}]",
                    record.user_id, reason, record.source
                ));
            }
            lines.push("解封：回复用户消息或使用 /unban <user_id>".into());
            bot.send_message(msg.chat.id, lines.join("\n")).await?;
        }
        Err(error) => {
            warn!(?error, "查询封禁记录失败");
            bot.send_message(msg.chat.id, "⚠️ 封禁记录查询失败，请稍后重试。")
                .await?;
        }
    }
    Ok(())
}

async fn handle_ignore(
    bot: &Bot,
    msg: &Message,
    state: &AppState,
    add: bool,
) -> ResponseResult<()> {
    let command = if add { "/ignore" } else { "/unignore" };
    if !require_group_command_admin(bot, msg, command).await? {
        return Ok(());
    }
    let Some((target, label)) = crate::handlers::moderation::resolve_target(msg) else {
        bot.send_message(
            msg.chat.id,
            format!("请回复目标用户的消息，或使用 {command} <user_id>。"),
        )
        .await?;
        return Ok(());
    };
    if add {
        match bot.get_chat_member(msg.chat.id, target).await {
            Ok(member) if member.kind.is_administrator() || member.kind.is_owner() => {
                bot.send_message(msg.chat.id, "❌ 不能忽略群管理员或群主。")
                    .await?;
                return Ok(());
            }
            Ok(_) => {}
            Err(error) => {
                warn!(?error, "忽略用户前校验成员失败");
                bot.send_message(msg.chat.id, "⚠️ 无法确认目标成员身份，请稍后重试。")
                    .await?;
                return Ok(());
            }
        }
        let operator = msg.from.as_ref().map(|user| user.id.0 as i64).unwrap_or(0);
        match state
            .moderation
            .ignore_user(msg.chat.id.0, target.0 as i64, &label, operator)
            .await
        {
            Ok(()) => {
                bot.send_message(
                    msg.chat.id,
                    format!("🙈 已忽略 {label}；其消息将跳过审核与 AI。"),
                )
                .await?;
            }
            Err(error) => {
                warn!(?error, "保存忽略用户失败");
                bot.send_message(msg.chat.id, "⚠️ 忽略用户失败，请稍后重试。")
                    .await?;
            }
        }
    } else {
        match state
            .moderation
            .unignore_user(msg.chat.id.0, target.0 as i64)
            .await
        {
            Ok(true) => {
                bot.send_message(msg.chat.id, format!("👀 已取消忽略 {label}。"))
                    .await?;
            }
            Ok(false) => {
                bot.send_message(msg.chat.id, format!("ℹ️ {label} 不在忽略列表中。"))
                    .await?;
            }
            Err(error) => {
                warn!(?error, "取消忽略用户失败");
                bot.send_message(msg.chat.id, "⚠️ 取消忽略失败，请稍后重试。")
                    .await?;
            }
        }
    }
    Ok(())
}

async fn handle_ignorelist(bot: &Bot, msg: &Message, state: &AppState) -> ResponseResult<()> {
    if !require_group_command_admin(bot, msg, "/ignorelist").await? {
        return Ok(());
    }
    match state.moderation.list_ignored(msg.chat.id.0).await {
        Ok(users) if users.is_empty() => {
            bot.send_message(msg.chat.id, "📭 本群暂无被忽略用户。")
                .await?;
        }
        Ok(users) => {
            let mut lines = vec![format!("🙈 忽略用户列表（{} 人）", users.len())];
            for user in users.into_iter().take(50) {
                let label = if user.username.trim().is_empty() {
                    user.user_id.to_string()
                } else {
                    user.username
                };
                lines.push(format!("• {label}（{}）", user.user_id));
            }
            lines.push("取消忽略：回复用户消息或使用 /unignore <user_id>".into());
            bot.send_message(msg.chat.id, lines.join("\n")).await?;
        }
        Err(error) => {
            warn!(?error, "查询忽略用户失败");
            bot.send_message(msg.chat.id, "⚠️ 忽略列表查询失败，请稍后重试。")
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod menu_tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn menu_commands_satisfy_telegram_constraints() {
        for (_, commands) in command_scopes() {
            let unique = commands
                .iter()
                .map(|command| command.command.as_str())
                .collect::<HashSet<_>>();

            assert_eq!(commands.len(), unique.len());
            assert!(commands.len() <= 100);
            assert!(commands.iter().all(|command| {
                (1..=32).contains(&command.command.len())
                    && command.command.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                    })
                    && (3..=256).contains(&command.description.chars().count())
            }));
        }
    }

    #[test]
    fn group_admin_menu_contains_persisted_moderation_commands() {
        let commands = group_admin_commands();
        for expected in [
            "stats",
            "ignore",
            "unignore",
            "ignorelist",
            "listspam",
            "listbanuser",
        ] {
            assert!(commands.iter().any(|command| command.command == expected));
        }
    }

    #[test]
    fn group_admin_menu_lists_sticker_commands() {
        let commands = group_admin_commands();
        for expected in ["stickerimport", "stickerlib", "stickerclear"] {
            assert!(
                commands.iter().any(|command| command.command == expected),
                "群管菜单缺少 {expected}（对应中文命令无法注册，Telegram 只允许 a-z0-9_）"
            );
        }
    }

    #[test]
    fn recognizes_only_same_chat_as_anonymous_admin() {
        let same_chat = message_with_sender_chat(-100123, -100123);
        assert!(is_anonymous_group_admin(&same_chat));
        assert_eq!(
            menu_owner(&same_chat, true),
            Some(crate::menu_session::MenuOwner::GroupAdministrators)
        );

        let linked_channel = message_with_sender_chat(-100123, -100456);
        assert!(!is_anonymous_group_admin(&linked_channel));

        let channel_bot = message_from_service_bot(-100123, TELEGRAM_CHANNEL_BOT_ID);
        assert!(is_anonymous_group_admin(&channel_bot));
        assert_eq!(
            menu_owner(&channel_bot, true),
            Some(crate::menu_session::MenuOwner::GroupAdministrators)
        );

        let anonymous_bot = message_from_service_bot(-100123, TELEGRAM_GROUP_ANONYMOUS_BOT_ID);
        assert!(is_anonymous_group_admin(&anonymous_bot));
    }

    fn message_with_sender_chat(chat_id: i64, sender_chat_id: i64) -> Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 1,
            "date": 1,
            "chat": {
                "id": chat_id,
                "title": "test group",
                "type": "supergroup"
            },
            "from": {
                "id": 1087968824_u64,
                "is_bot": true,
                "first_name": "Group",
                "username": "GroupAnonymousBot"
            },
            "sender_chat": {
                "id": sender_chat_id,
                "title": "sender",
                "type": "supergroup"
            },
            "text": "/config"
        }))
        .expect("valid Telegram message fixture")
    }

    fn message_from_service_bot(chat_id: i64, user_id: u64) -> Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 1,
            "date": 1,
            "chat": {
                "id": chat_id,
                "title": "test group",
                "type": "supergroup"
            },
            "from": {
                "id": user_id,
                "is_bot": true,
                "first_name": "Telegram Service"
            },
            "text": "/menu"
        }))
        .expect("valid Telegram service message fixture")
    }

    fn memory_item(
        scope: rmiobot_storage::MemoryScope,
        kind: &str,
        content: &str,
        updated_at: &str,
    ) -> rmiobot_storage::PersonalMemoryListItem {
        rmiobot_storage::PersonalMemoryListItem {
            scope,
            memory_key: "k".into(),
            kind: kind.into(),
            content: content.into(),
            confidence: 0.9,
            updated_at: updated_at.into(),
        }
    }

    /// `/记忆` 必须分别标出「跨群可见」与「只在本群可见」，并带日期。
    #[test]
    fn memory_listing_marks_scope_kind_and_date() {
        let listing = rmiobot_storage::PersonalMemoryListing {
            global: vec![memory_item(
                rmiobot_storage::MemoryScope::Global,
                "preference",
                "对花生过敏",
                "2026-11-07 10:00:00",
            )],
            session: vec![memory_item(
                rmiobot_storage::MemoryScope::Session,
                "relationship",
                "本群把周一叫作副本重置日",
                "2026-11-05 22:13:04",
            )],
        };
        let text = render_memory_listing(&listing, false);
        assert!(text.contains("关于你的全局记忆（跨群可见"), "{text}");
        assert!(text.contains("本群记忆（只在这里可见"), "{text}");
        assert!(text.contains("• [偏好] 对花生过敏 · 2026-11-07"), "{text}");
        assert!(
            text.contains("• [关系] 本群把周一叫作副本重置日 · 2026-11-05"),
            "{text}"
        );
        assert!(text.contains("/忘记"), "{text}");
    }

    #[test]
    fn memory_listing_in_private_chat_says_session() {
        let listing = rmiobot_storage::PersonalMemoryListing {
            global: Vec::new(),
            session: vec![memory_item(
                rmiobot_storage::MemoryScope::Session,
                "habit",
                "习惯深夜出没",
                "2026-11-06 01:02:03",
            )],
        };
        let text = render_memory_listing(&listing, true);
        assert!(text.contains("本会话记忆"), "{text}");
        assert!(!text.contains("本群记忆"), "{text}");
    }

    #[test]
    fn empty_memory_listing_is_friendly() {
        let text = render_memory_listing(&rmiobot_storage::PersonalMemoryListing::default(), false);
        assert!(text.contains("还没有关于你的记忆"), "{text}");
    }
}
