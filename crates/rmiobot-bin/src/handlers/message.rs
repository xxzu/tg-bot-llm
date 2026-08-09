use crate::present::{send_live_stream, send_pipeline_reply, start_typing_keepalive};
use crate::spam;
use crate::state::AppState;
use rmiobot_core::{ChatType, IncomingChatContext};
use rmiobot_pipeline::{build_incoming_context, classify_for_pre_gate, BotConversationTurn};
use rmiobot_storage::GroupSettings;
use teloxide::prelude::*;
use teloxide::sugar::request::RequestReplyExt;
use teloxide::types::Me;
use tracing::{debug, warn};

pub async fn handle_chat_message(bot: Bot, msg: Message, state: AppState) -> ResponseResult<()> {
    let Some(user) = msg.from.clone() else {
        return Ok(());
    };
    let user_id = user.id.0 as i64;
    let from_bot = user.is_bot;

    let me: Me = bot.get_me().await?;
    let bot_id = me.id.0 as i64;
    let bot_username = me.username.as_deref().unwrap_or("").to_string();

    let mut text = msg
        .text()
        .or_else(|| msg.caption())
        .unwrap_or("")
        .to_string();
    if text.is_empty() && msg.voice().is_none() && msg.photo().is_none() && msg.sticker().is_none()
    {
        return Ok(());
    }

    let chat_type = map_chat_type(&msg.chat);
    let chat_id = msg.chat.id.0;
    if chat_type.is_group_like() {
        match state.moderation.is_ignored(chat_id, user_id).await {
            Ok(true) => {
                debug!(chat_id, user_id, "忽略列表命中，跳过审核与 AI");
                return Ok(());
            }
            Ok(false) => {}
            Err(error) => {
                warn!(
                    ?error,
                    chat_id, user_id, "读取忽略列表失败，按 fail-open 继续"
                );
            }
        }
    }
    let group_settings = state.groups.get(chat_id).await.unwrap_or_else(|e| {
        warn!(?e, chat_id, "读取群配置失败，使用默认");
        rmiobot_storage::GroupSettings::defaults(chat_id)
    });
    let media_ai_enabled = if chat_type.is_group_like() {
        group_settings.ai_reply && state.config.agent.enabled
    } else {
        state.config.agent.enabled
    };
    let reply_to_message_id = msg.reply_to_message().map(|reply| reply.id.0);
    let reply_to_user_id = msg
        .reply_to_message()
        .and_then(|reply| reply.from.as_ref())
        .map(|user| user.id.0 as i64);
    let reply_to_sender_name = msg.reply_to_message().and_then(reply_sender_name);
    let reply_to_message_text = msg.reply_to_message().map(reply_message_content);
    let is_reply_to_bot = msg
        .reply_to_message()
        .and_then(|r| r.from.as_ref())
        .map(|u| u.id.0 as i64 == bot_id)
        .unwrap_or(false);
    let is_mention = mentions_bot(text.as_str(), &bot_username);
    let mut bot_turn: Option<BotConversationTurn> = None;

    if msg.photo().is_some() {
        let is_first_group_photo = if chat_type.is_group_like() {
            match state
                .media_learning
                .claim_first_group_photo(chat_id, user_id)
                .await
            {
                Ok(first) => first,
                Err(error) => {
                    warn!(
                        ?error,
                        chat_id, user_id, "记录群成员首图失败，按 fail-open 跳过自动审核"
                    );
                    false
                }
            }
        } else {
            false
        };
        if is_first_group_photo && group_settings.vl_image_mod_enabled {
            match crate::media::moderate_group_photo(
                &bot,
                &msg,
                state.config.agent.media_max_bytes,
                &state.llm,
            )
            .await
            {
                Ok(decision)
                    if decision.violation
                        && decision.confidence
                            >= state.config.agent.image_moderation_confidence =>
                {
                    if enforce_image_violation(&bot, &msg, &state, &decision).await? {
                        return Ok(());
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    warn!(?error, chat_id, "VL 图片审核失败，按 fail-open 放行");
                }
            }
        }
        if !media_ai_enabled {
            return Ok(());
        }
        let mut media_ctx = build_incoming_context(
            user_id,
            chat_id,
            chat_type,
            msg.id.0,
            if text.trim().is_empty() {
                "[图片]"
            } else {
                &text
            },
            reply_to_message_id,
            reply_to_user_id,
            reply_to_sender_name.clone(),
            reply_to_message_text.clone(),
            false,
            false,
            is_reply_to_bot,
            is_mention,
            &state.config.performance,
        );
        let media_bot_turn =
            match admit_bot_conversation_turn(&state, &media_ctx, &group_settings, from_bot) {
                Ok(turn) => turn,
                Err(()) => return Ok(()),
            };
        apply_bot_follow_up_override(&mut media_ctx, media_bot_turn.as_ref());
        if chat_type.is_group_like()
            && state.pipeline.current_trigger_kind(&media_ctx) == rmiobot_core::TriggerKind::None
        {
            return Ok(());
        }
        match crate::media::describe_photo(
            &bot,
            &msg,
            state.config.agent.media_max_bytes,
            &state.llm,
            chat_id,
        )
        .await
        {
            Ok(reply) => {
                send_pipeline_reply(
                    &bot,
                    msg.chat.id,
                    Some(msg.clone()),
                    &reply,
                    chat_type,
                    rmiobot_core::ReplyDeliveryMode::MultiSegment,
                    &state.config.performance,
                )
                .await?;
                if let Some(turn) = media_bot_turn {
                    turn.complete();
                }
                let prompt = if text.trim().is_empty() {
                    "[图片]".to_string()
                } else {
                    text.clone()
                };
                let _ = state
                    .conversations
                    .append_user(chat_id, user_id, &prompt, msg.id.0)
                    .await;
                let _ = state
                    .conversations
                    .append_assistant(chat_id, &reply, msg.id.0 + 1)
                    .await;
            }
            Err(error) => {
                warn!(?error, chat_id, "图片理解失败");
                bot.send_message(
                    msg.chat.id,
                    "⚠️ 图片处理暂时不可用，请稍后重试或更换视觉模型。",
                )
                .reply_to(msg.id)
                .await?;
            }
        }
        return Ok(());
    }

    let is_sticker = msg.sticker().is_some();
    if let Some(sticker) = msg.sticker() {
        if let Err(error) = state
            .media_learning
            .observe_sticker(
                chat_id,
                &sticker.file.unique_id.0,
                &sticker.file.id.0,
                sticker.emoji.as_deref(),
                sticker.set_name.as_deref(),
            )
            .await
        {
            warn!(?error, chat_id, "学习表情包元数据失败");
        }
        if !media_ai_enabled {
            return Ok(());
        }
        let emoji = sticker.emoji.as_deref().unwrap_or("未知");
        let placeholder = format!("[表情包 emoji={emoji}]");
        let mut media_ctx = build_incoming_context(
            user_id,
            chat_id,
            chat_type,
            msg.id.0,
            &placeholder,
            reply_to_message_id,
            reply_to_user_id,
            reply_to_sender_name.clone(),
            reply_to_message_text.clone(),
            false,
            false,
            is_reply_to_bot,
            false,
            &state.config.performance,
        );
        bot_turn = match admit_bot_conversation_turn(&state, &media_ctx, &group_settings, from_bot)
        {
            Ok(turn) => turn,
            Err(()) => return Ok(()),
        };
        apply_bot_follow_up_override(&mut media_ctx, bot_turn.as_ref());
        if chat_type.is_group_like()
            && state.pipeline.current_trigger_kind(&media_ctx) == rmiobot_core::TriggerKind::None
        {
            return Ok(());
        }
        let understanding = match crate::media::describe_sticker(
            &bot,
            &msg,
            state.config.agent.media_max_bytes,
            &state.llm,
            chat_id,
        )
        .await
        {
            Ok(description) => {
                if let Err(error) = state
                    .media_learning
                    .describe_sticker(chat_id, &sticker.file.unique_id.0, &description)
                    .await
                {
                    warn!(?error, chat_id, "保存表情包理解结果失败");
                }
                description
            }
            Err(error) => {
                warn!(
                    ?error,
                    chat_id, "表情包视觉理解失败，使用 Telegram 元数据继续"
                );
                format!("表达 emoji {emoji} 对应的情绪")
            }
        };
        text = format!("我发送了一个 Telegram 表情包（emoji：{emoji}）。视觉含义：{understanding}");
    }

    if msg.voice().is_some() {
        if !media_ai_enabled {
            return Ok(());
        }
        match crate::media::transcribe_voice(
            &bot,
            &msg,
            state.config.agent.media_max_bytes,
            &state.llm,
        )
        .await
        {
            Ok(transcript) => text = transcript,
            Err(error) => {
                warn!(?error, chat_id, "语音转写失败");
                bot.send_message(msg.chat.id, "⚠️ 语音识别暂时不可用，请稍后重试。")
                    .reply_to(msg.id)
                    .await?;
                return Ok(());
            }
        }
    }

    if chat_type.is_group_like() && !text.trim().is_empty() {
        let username = user.username.clone().unwrap_or_else(|| user.full_name());
        if let Err(error) = state
            .message_cache
            .append(chat_id, msg.id.0, user_id, &username, &text)
            .await
        {
            warn!(?error, chat_id, "缓存群消息失败");
        }
        if let Some(rag) = &state.rag {
            if let Err(error) = rag
                .index_message(chat_id, msg.id.0, user_id, &username, &text)
                .await
            {
                warn!(?error, chat_id, "写入 RAG 待索引消息失败");
            }
        }
        if msg.id.0.rem_euclid(50) == 0 {
            let _ = state.message_cache.prune(chat_id, 500).await;
        }
    }

    let global_bayes = state.config.bayes_spam.enabled;
    let bayes_enabled = global_bayes && group_settings.bayes_enabled;
    let operator_is_anonymous_admin = chat_type.is_group_like()
        && msg
            .sender_chat
            .as_ref()
            .is_some_and(|sender_chat| sender_chat.id == msg.chat.id);

    if chat_type.is_group_like() && bayes_enabled && !is_sticker {
        let ctx_probe = build_incoming_context(
            user_id,
            chat_id,
            chat_type,
            msg.id.0,
            &text,
            reply_to_message_id,
            reply_to_user_id,
            reply_to_sender_name.clone(),
            reply_to_message_text.clone(),
            operator_is_anonymous_admin,
            msg.voice().is_some(),
            false,
            false,
            &state.config.performance,
        );
        let mut gate = state.pipeline.pre_gate_deps().clone();
        gate.chat_bayes_enabled = Some(true);
        let classification = classify_for_pre_gate(&ctx_probe, &gate);
        if classification.is_spam {
            spam::handle_bayes_spam(&bot, &msg, &state, classification.p_spam)
                .await
                .map_err(|e| {
                    warn!(?e, "spam 处置失败");
                    e
                })?;
            return Ok(());
        }
    }

    let mut ctx = build_incoming_context(
        user_id,
        chat_id,
        chat_type,
        msg.id.0,
        &text,
        reply_to_message_id,
        reply_to_user_id,
        reply_to_sender_name,
        reply_to_message_text,
        operator_is_anonymous_admin,
        msg.voice().is_some(),
        is_reply_to_bot,
        is_mention,
        &state.config.performance,
    );

    if from_bot && chat_type.is_group_like() && bot_turn.is_none() {
        bot_turn = match admit_bot_conversation_turn(&state, &ctx, &group_settings, true) {
            Ok(turn) => turn,
            Err(()) => return Ok(()),
        };
    }
    apply_bot_follow_up_override(&mut ctx, bot_turn.as_ref());

    let mut ai_enabled = if chat_type.is_group_like() {
        group_settings.ai_reply && state.config.agent.enabled
    } else {
        state.config.agent.enabled
    };

    // 群级节流：高频消息时降级关闭 AI（spam 检测已在上方执行，不受影响）。
    if ai_enabled && chat_type.is_group_like() {
        let interval_ms = (state.config.performance.throttle_spin_sec * 1000.0) as u64;
        if !state.throttle.allow(chat_id, interval_ms) {
            debug!(chat_id, "群级节流命中，本条跳过 AI");
            if from_bot {
                return Ok(());
            }
            ai_enabled = false;
        }
    }

    let bot_guard_enabled = state.config.bot_guard.enabled && group_settings.bot_guard_enabled;
    let typing_task = if ai_enabled
        && state.pipeline.current_trigger_kind(&ctx) != rmiobot_core::TriggerKind::None
    {
        Some(
            start_typing_keepalive(
                &bot,
                msg.chat.id,
                state.config.performance.typing_keepalive_interval_sec,
            )
            .await,
        )
    } else {
        None
    };

    let live_stream_enabled = ai_enabled && state.config.agent.streaming;
    let (stream_tx, stream_task) = if live_stream_enabled {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let stream_bot = bot.clone();
        let stream_message = msg.clone();
        let stream_perf = state.config.performance.clone();
        let task = tokio::spawn(async move {
            send_live_stream(
                &stream_bot,
                stream_message.chat.id,
                Some(stream_message),
                rx,
                &stream_perf,
            )
            .await
        });
        (Some(tx), Some(task))
    } else {
        (None, None)
    };

    let outcome = state
        .pipeline
        .process_with_group_flags_stream(
            ctx,
            ai_enabled,
            bayes_enabled,
            bot_guard_enabled,
            from_bot,
            stream_tx,
        )
        .await;
    if let Some(task) = typing_task {
        task.abort();
        let _ = task.await;
    }
    let live_stream_sent = match stream_task {
        Some(task) => task.await.unwrap_or(false),
        None => false,
    };

    if outcome.handled {
        if let Some(reply) = outcome.response_text {
            if !live_stream_sent {
                send_pipeline_reply(
                    &bot,
                    msg.chat.id,
                    Some(msg.clone()),
                    &reply,
                    chat_type,
                    outcome.delivery_mode,
                    &state.config.performance,
                )
                .await?;
            }
            if let Some(turn) = bot_turn.take() {
                turn.complete();
            }

            // 记录本轮对话历史（user + assistant），供下次多轮注入。
            // 在 dispatch 之后写入，避免当前用户消息被重复注入。
            let _ = state
                .conversations
                .append_user(chat_id, user_id, &text, msg.id.0)
                .await;
            let _ = state
                .conversations
                .append_assistant(chat_id, &reply, msg.id.0 + 1)
                .await;
            if state.config.performance.short_term_memory_rounds > 0 {
                // 短期记忆只注入 rounds * 2 条；DB 多保留一倍，便于过滤坏记录后补足。
                let keep = state.config.performance.short_term_memory_rounds * 4;
                let _ = state.conversations.prune(chat_id, keep).await;
            }
        } else {
            debug!(
                chat_id,
                trigger = ?outcome.trigger_kind,
                "pipeline handled without reply"
            );
        }
    }

    Ok(())
}

async fn enforce_image_violation(
    bot: &Bot,
    msg: &Message,
    state: &AppState,
    decision: &crate::media::ImageModerationDecision,
) -> ResponseResult<bool> {
    let Some(user) = msg.from.as_ref() else {
        return Ok(false);
    };
    let member = match bot.get_chat_member(msg.chat.id, user.id).await {
        Ok(member) => member,
        Err(error) => {
            warn!(?error, "VL 审核无法校验目标权限，按 fail-open 放行");
            return Ok(false);
        }
    };
    if member.kind.is_administrator() || member.kind.is_owner() {
        return Ok(false);
    }
    if let Err(error) = bot.delete_message(msg.chat.id, msg.id).await {
        warn!(?error, "VL 判定违规但删除图片失败");
        return Ok(true);
    }

    let violation_type = match decision.violation_type.as_str() {
        "spam" | "scam" | "porno" | "gambling" => decision.violation_type.as_str(),
        _ => "other",
    };
    let reason: String = decision.reason.chars().take(80).collect();
    let mut action = "删除";
    let mut warning_count = None;
    if violation_type == "porno" {
        if bot.ban_chat_member(msg.chat.id, user.id).await.is_ok() {
            action = "删除并封禁";
            if let Err(error) = state
                .moderation
                .record_ban(
                    msg.chat.id.0,
                    user.id.0 as i64,
                    user.username.as_deref().unwrap_or(""),
                    &reason,
                    0,
                    "vision_auto",
                )
                .await
            {
                warn!(?error, "VL 封禁记录保存失败");
            }
        }
    } else {
        match state
            .warnings
            .increment_warning(msg.chat.id.0, user.id.0 as i64)
            .await
        {
            Ok(count) => {
                warning_count = Some(count);
                action = "删除并警告";
                if violation_type == "scam"
                    && count >= state.config.bayes_spam.ban_threshold
                    && bot.ban_chat_member(msg.chat.id, user.id).await.is_ok()
                {
                    action = "删除、警告并封禁";
                    if let Err(error) = state
                        .moderation
                        .record_ban(
                            msg.chat.id.0,
                            user.id.0 as i64,
                            user.username.as_deref().unwrap_or(""),
                            &reason,
                            0,
                            "vision_auto",
                        )
                        .await
                    {
                        warn!(?error, "VL 封禁记录保存失败");
                    }
                }
            }
            Err(error) => warn!(?error, "VL 违规警告计数失败"),
        }
    }
    let username = user.username.clone().unwrap_or_else(|| user.full_name());
    let _ = state
        .moderation
        .record_violation(
            msg.chat.id.0,
            user.id.0 as i64,
            &username,
            msg.caption().unwrap_or("[图片]"),
            violation_type,
            action,
        )
        .await;
    let warning = warning_count
        .map(|count| format!("，累计警告 {count} 次"))
        .unwrap_or_default();
    let reason_text = if reason.trim().is_empty() {
        String::new()
    } else {
        format!("；原因：{reason}")
    };
    bot.send_message(
        msg.chat.id,
        format!(
            "⚠️ VL 图片审核：已{action}用户 {} 的违规图片（类型：{violation_type}{warning}）{reason_text}",
            user.id.0
        ),
    )
    .await?;
    Ok(true)
}

fn admit_bot_conversation_turn(
    state: &AppState,
    ctx: &IncomingChatContext,
    settings: &GroupSettings,
    from_bot: bool,
) -> Result<Option<BotConversationTurn>, ()> {
    if !from_bot || !ctx.chat_type.is_group_like() {
        return Ok(None);
    }
    if !settings.ai_reply || !state.config.agent.enabled || !settings.reply_to_bots_enabled {
        debug!(
            chat_id = ctx.chat_id,
            bot_id = ctx.user_id,
            ai_reply = settings.ai_reply,
            reply_to_bots = settings.reply_to_bots_enabled,
            "群内 Bot 回复开关阻断消息"
        );
        return Err(());
    }

    state
        .bot_conversations
        .try_admit(ctx)
        .map(Some)
        .ok_or_else(|| {
            debug!(
                chat_id = ctx.chat_id,
                bot_id = ctx.user_id,
                reply_to_message_id = ctx.reply_to_message_id,
                "群内 Bot 消息未开启新会话或 10 轮额度已耗尽"
            );
        })
}

fn apply_bot_follow_up_override(ctx: &mut IncomingChatContext, turn: Option<&BotConversationTurn>) {
    if turn.is_some_and(BotConversationTurn::force_follow_up) {
        ctx.is_follow_up = true;
    }
}

fn map_chat_type(chat: &teloxide::types::Chat) -> ChatType {
    if chat.is_private() {
        ChatType::Private
    } else if chat.is_supergroup() {
        ChatType::Supergroup
    } else if chat.is_group() {
        ChatType::Group
    } else if chat.is_channel() {
        ChatType::Channel
    } else {
        ChatType::Private
    }
}

const MAX_REPLY_CONTEXT_CHARS: usize = 4_000;

fn reply_sender_name(message: &Message) -> Option<String> {
    if let Some(user) = message.from.as_ref() {
        return Some(
            user.username
                .as_ref()
                .map(|username| format!("@{username}"))
                .unwrap_or_else(|| user.full_name()),
        );
    }

    message
        .sender_chat
        .as_ref()
        .and_then(|chat| chat.title())
        .map(str::to_owned)
}

fn reply_message_content(message: &Message) -> String {
    let content = message
        .text()
        .or_else(|| message.caption())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| media_placeholder(message));
    truncate_reply_context(content, MAX_REPLY_CONTEXT_CHARS)
}

fn media_placeholder(message: &Message) -> &'static str {
    if message.photo().is_some() {
        "[图片]"
    } else if message.voice().is_some() {
        "[语音]"
    } else if message.video().is_some() {
        "[视频]"
    } else if message.video_note().is_some() {
        "[视频消息]"
    } else if message.audio().is_some() {
        "[音频]"
    } else if message.document().is_some() {
        "[文件]"
    } else if message.sticker().is_some() {
        "[贴纸]"
    } else if message.animation().is_some() {
        "[动图]"
    } else if message.contact().is_some() {
        "[联系人]"
    } else if message.location().is_some() || message.venue().is_some() {
        "[位置]"
    } else if message.poll().is_some() {
        "[投票]"
    } else {
        "[非文本消息]"
    }
}

fn truncate_reply_context(content: &str, max_chars: usize) -> String {
    if content.chars().count() <= max_chars {
        return content.to_owned();
    }

    let mut truncated = content.chars().take(max_chars).collect::<String>();
    truncated.push_str("…（引用内容已截断）");
    truncated
}

fn mentions_bot(text: &str, bot_username: &str) -> bool {
    if bot_username.is_empty() || text.is_empty() {
        return false;
    }
    text.to_lowercase()
        .contains(&format!("@{bot_username}").to_lowercase())
}
