use crate::present::{send_live_stream, send_pipeline_reply, start_typing_keepalive};
use crate::spam;
use crate::state::AppState;
use rmiobot_agent::{
    MemoryExtraction, MemoryExtractionAction, MemoryExtractionScope, PersonalMemoryContext,
    PersonalMemoryFact,
};
use rmiobot_core::{AdminState, ChatType, IncomingChatContext, TrustedChatContext};
use rmiobot_pipeline::{build_incoming_context, classify_for_pre_gate, BotConversationTurn};
use rmiobot_storage::GroupSettings;
use rmiobot_storage::{PersonalMemoryMutation, GLOBAL_MEMORY_SCOPE};
use teloxide::prelude::*;
use teloxide::sugar::request::RequestReplyExt;
use teloxide::types::{ChatMemberKind, FileId, Me, UserId};
use tracing::{debug, info, warn};

pub async fn handle_chat_message(bot: Bot, msg: Message, state: AppState) -> ResponseResult<()> {
    // 群消息随机点表情：后台 fire-and-forget，不影响主流程，失败静默。
    crate::reaction::spawn_maybe_react(bot.clone(), state.config.clone(), &msg);
    let Some(user) = msg.from.clone() else {
        return Ok(());
    };
    let user_id = user.id.0 as i64;
    let sender_name = Some(user.full_name());
    let sender_username = user.username.clone();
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

    // 被引用的图片：用户「回复一张图」提问时，图片在被回复的消息里，而不在 msg 里。
    // 原实现只判断 msg.photo()，导致「引用的图」场景图片完全丢失（bot 只能答"看不到"）。
    let quoted_photo = if msg.photo().is_none() {
        msg.reply_to_message()
            .filter(|reply| reply.photo().is_some())
    } else {
        None
    };

    if msg.photo().is_some() || quoted_photo.is_some() {
        // 群首图审核只针对「直接发送」的图片；引用的图片跳过自动审核
        let is_first_group_photo = if msg.photo().is_some() && chat_type.is_group_like() {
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
            sender_name.clone(),
            sender_username.clone(),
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
        // 直接发图且未被唤醒 → 静默丢弃（原行为）。
        // ⚠️「引用的图」不能这样丢弃：用户回复一张图提问时若在这里 return，
        // 消息既没被理解、也没有任何回复，表现为「bot 完全卡住没响应」。
        if msg.photo().is_some() {
            return Ok(());
        }
        match crate::media::describe_photo(
            &bot,
            quoted_photo.unwrap_or(&msg),
            state.config.agent.media_max_bytes,
            &state.llm,
            chat_id,
        )
        .await
        {
            Ok(reply) => {
                let delivery = send_pipeline_reply(
                    &bot,
                    msg.chat.id,
                    Some(msg.clone()),
                    &reply,
                    chat_type,
                    rmiobot_core::ReplyDeliveryMode::MultiSegment,
                    state.config.agent.reply_max_chars,
                    &state.config.performance,
                )
                .await?;
                if let Some(message_id) = delivery.last_message_id {
                    state
                        .pipeline
                        .record_delivered_reply(chat_id, user_id, &reply, message_id, &text);
                }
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
                    .append_assistant(
                        chat_id,
                        &reply,
                        delivery.last_message_id.unwrap_or(msg.id.0 + 1),
                    )
                    .await;
                if state.config.personal_memory.enabled
                    && !from_bot
                    && !looks_like_delivery_error(&reply)
                {
                    spawn_personal_memory_review(
                        state.clone(),
                        user_id,
                        chat_id,
                        msg.id.0,
                        prompt,
                        reply,
                    );
                }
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
        let semantic_learning_claimed = if from_bot || !chat_type.is_group_like() {
            false
        } else {
            claim_sticker_semantic_learning(&state, chat_id, &sticker.file.unique_id.0).await
        };
        let emoji = sticker.emoji.as_deref().unwrap_or("未知");
        let placeholder = format!("[表情包 emoji={emoji}]");
        let mut media_ctx = build_incoming_context(
            user_id,
            sender_name.clone(),
            sender_username.clone(),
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
            if semantic_learning_claimed {
                spawn_sticker_semantic_learning(
                    bot.clone(),
                    msg.clone(),
                    state.clone(),
                    chat_id,
                    sticker.file.unique_id.0.clone(),
                );
            }
            return Ok(());
        }
        if semantic_learning_claimed {
            if let Err(error) =
                learn_sticker_semantics(&bot, &msg, &state, chat_id, &sticker.file.unique_id.0)
                    .await
            {
                mark_sticker_learning_failed(&state, chat_id, &sticker.file.unique_id.0, &error)
                    .await;
                warn!(?error, chat_id, "Chinese-CLIP 表情包学习失败");
            }
        }
        // 图文索引不再依赖生成式视觉模型；只有贴纸本身显式触发对话时，
        // 才额外生成自然语言描述供主对话理解。
        let understanding = match crate::media::describe_sticker(
            &bot,
            &msg,
            state.config.agent.media_max_bytes,
            &state.llm,
            chat_id,
        )
        .await
        {
            Ok(description) => description,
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
            sender_name.clone(),
            sender_username.clone(),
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
        sender_name,
        sender_username,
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
    let trigger_kind = state.pipeline.current_trigger_kind(&ctx);
    if ai_enabled && chat_type.is_group_like() && trigger_kind != rmiobot_core::TriggerKind::None {
        ctx.trusted_chat = Some(
            load_trusted_chat_context(
                &bot,
                msg.chat.id,
                msg.chat.title().map(str::to_owned),
                me.id,
                user.id,
                operator_is_anonymous_admin,
            )
            .await,
        );
    }
    let typing_task = if ai_enabled && trigger_kind != rmiobot_core::TriggerKind::None {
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
        let stream_max_chars = state.config.agent.reply_max_chars;
        let task = tokio::spawn(async move {
            send_live_stream(
                &stream_bot,
                stream_message.chat.id,
                Some(stream_message),
                rx,
                stream_max_chars,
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
    let live_delivery = match stream_task {
        Some(task) => task.await.unwrap_or_default(),
        None => Default::default(),
    };

    if outcome.handled {
        if let Some(reply) = outcome.response_text {
            let delivery = if live_delivery.sent {
                live_delivery
            } else {
                send_pipeline_reply(
                    &bot,
                    msg.chat.id,
                    Some(msg.clone()),
                    &reply,
                    chat_type,
                    outcome.delivery_mode,
                    state.config.agent.reply_max_chars,
                    &state.config.performance,
                )
                .await?
            };
            if let Some(message_id) = delivery.last_message_id {
                state
                    .pipeline
                    .record_delivered_reply(chat_id, user_id, &reply, message_id, &text);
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
                .append_assistant(
                    chat_id,
                    &reply,
                    delivery.last_message_id.unwrap_or(msg.id.0 + 1),
                )
                .await;
            if state.config.performance.short_term_memory_rounds > 0 {
                // 短期记忆只注入 rounds * 2 条；DB 多保留一倍，便于过滤坏记录后补足。
                let keep = state.config.performance.short_term_memory_rounds * 4;
                let _ = state.conversations.prune(chat_id, keep).await;
            }
            if state.config.personal_memory.enabled
                && !from_bot
                && !looks_like_delivery_error(&reply)
            {
                spawn_personal_memory_review(
                    state.clone(),
                    user_id,
                    chat_id,
                    msg.id.0,
                    text.clone(),
                    reply,
                );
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

fn spawn_personal_memory_review(
    state: AppState,
    user_id: i64,
    chat_id: i64,
    message_id: i32,
    current_user_message: String,
    assistant_reply: String,
) {
    tokio::spawn(async move {
        let config = &state.config.personal_memory;
        let high_signal = has_personal_memory_signal(&current_user_message);
        let due = match state
            .personal_memories
            .claim_review(user_id, chat_id, config.review_interval_turns, high_signal)
            .await
        {
            Ok(due) => due,
            Err(error) => {
                warn!(?error, user_id, chat_id, "认领个性化记忆提炼失败，静默跳过");
                return;
            }
        };
        if !due {
            return;
        }

        let recent = match state
            .conversations
            .recent_user_messages(chat_id, user_id, config.review_interval_turns.clamp(3, 10))
            .await
        {
            Ok(messages) if !messages.is_empty() => messages,
            Ok(_) => vec![current_user_message],
            Err(error) => {
                warn!(
                    ?error,
                    user_id, chat_id, "读取记忆提炼上下文失败，使用当前消息"
                );
                vec![current_user_message]
            }
        };
        let existing = match state
            .personal_memories
            .snapshot(
                user_id,
                chat_id,
                config.min_confidence,
                config.max_entries_per_scope,
            )
            .await
        {
            Ok(snapshot) => PersonalMemoryContext {
                global: snapshot
                    .global
                    .into_iter()
                    .map(|entry| PersonalMemoryFact {
                        key: entry.memory_key,
                        content: entry.content,
                        tags: entry.tags,
                        valid_from: entry.valid_from,
                    })
                    .collect(),
                chat: snapshot
                    .chat
                    .into_iter()
                    .map(|entry| PersonalMemoryFact {
                        key: entry.memory_key,
                        content: entry.content,
                        tags: entry.tags,
                        valid_from: entry.valid_from,
                    })
                    .collect(),
                // 提炼只需要细粒度事实，画像与自我笔记不参与。
                profile: None,
                self_notes: Vec::new(),
            },
            Err(error) => {
                warn!(
                    ?error,
                    user_id, chat_id, "读取已有个性化记忆失败，按空记忆提炼"
                );
                PersonalMemoryContext::default()
            }
        };

        let extracted = match state
            .llm
            .extract_personal_memory(
                chat_id,
                &recent,
                &assistant_reply,
                &existing,
                config.extraction_timeout_sec,
            )
            .await
        {
            Ok(extracted) => extracted,
            Err(error) => {
                debug!(%error, user_id, chat_id, "后台个性化记忆提炼失败，静默跳过");
                return;
            }
        };

        let mut applied = 0_u64;
        for extraction in extracted.memories {
            // 群友随口教的「听到 A 就接 B」→ 自动入库为 cue，失败只 warn 不中断。
            if let MemoryExtractionAction::CreateCue { trigger, reply } = &extraction.action {
                match state.cues.add(chat_id, trigger, reply, user_id).await {
                    Ok(cue_id) => {
                        debug!(user_id, chat_id, cue_id, "记忆整理自动收录接梗");
                    }
                    Err(error) => {
                        warn!(?error, user_id, chat_id, "自动收录接梗失败，静默跳过");
                    }
                }
                continue;
            }
            let Some(mutation) = memory_mutation(extraction, chat_id, config.min_confidence) else {
                continue;
            };
            match state
                .personal_memories
                .apply_mutations(
                    user_id,
                    chat_id,
                    message_id,
                    &[mutation],
                    config.min_confidence,
                    config.max_entries_per_scope,
                )
                .await
            {
                Ok(count) => applied += count,
                Err(error) => {
                    warn!(?error, user_id, chat_id, "个性化记忆候选未通过安全校验");
                }
            }
        }
        if let Some(profile) = extracted.profile.as_deref() {
            match state
                .personal_memories
                .save_profile(user_id, profile, chat_id)
                .await
            {
                Ok(()) => debug!(user_id, chat_id, "用户画像已更新"),
                Err(error) => warn!(?error, user_id, chat_id, "写入用户画像失败，静默跳过"),
            }
        }
        if applied > 0 {
            debug!(user_id, chat_id, applied, "后台个性化记忆已自然更新");
        }
    });
}

fn memory_mutation(
    extraction: MemoryExtraction,
    chat_id: i64,
    min_confidence: f64,
) -> Option<PersonalMemoryMutation> {
    if !extraction.confidence.is_finite() || extraction.confidence < min_confidence {
        return None;
    }
    let scope_chat_id = match extraction.scope {
        MemoryExtractionScope::Global => GLOBAL_MEMORY_SCOPE,
        MemoryExtractionScope::Session => chat_id,
    };
    match extraction.action {
        // 接梗由 cue store 处理，不落个性化记忆。
        MemoryExtractionAction::CreateCue { .. } => None,
        MemoryExtractionAction::Remove => Some(PersonalMemoryMutation::Remove {
            scope_chat_id,
            memory_key: extraction.key,
        }),
        MemoryExtractionAction::Upsert => Some(PersonalMemoryMutation::Upsert {
            scope_chat_id: if extraction.kind == "relationship" {
                chat_id
            } else {
                scope_chat_id
            },
            memory_key: extraction.key,
            kind: extraction.kind,
            content: extraction.content,
            confidence: extraction.confidence,
            tags: extraction.tags,
            valid_from: extraction.valid_from,
        }),
    }
}

fn has_personal_memory_signal(text: &str) -> bool {
    let normalized = text.trim().to_ascii_lowercase();
    [
        "我叫",
        "叫我",
        "称呼我",
        "我是",
        "我喜欢",
        "我不喜欢",
        "我讨厌",
        "我偏好",
        "我习惯",
        "我一般",
        "我一直",
        "我现在用",
        "我改用",
        "别叫我",
        "不要叫我",
        "其实我",
        "不是，我",
        "记住",
        // 过敏/忌口属于安全相关的个人事实，值得当轮就提炼（其余事实等周期提炼即可）。
        "过敏",
        // 群友现场教接梗：「以后有人说 X 你就接 Y」——立刻触发一次整理，好让 cue 及时入库。
        "以后有人说",
        "以后有人",
        "你就接",
    ]
    .iter()
    .any(|signal| normalized.contains(signal))
}

fn looks_like_delivery_error(reply: &str) -> bool {
    let reply = reply.trim();
    reply.starts_with('⚠')
        || reply.starts_with('❌')
        || reply.contains("模型响应超时")
        || reply.contains("模型未配置")
        || reply.contains("暂时无法连接模型")
}

pub(crate) fn spawn_sticker_embedding_backfill(bot: Bot, state: AppState) {
    let Some(embeddings) = state.sticker_embeddings.clone() else {
        return;
    };
    tokio::spawn(async move {
        let candidates = match state
            .media_learning
            .stickers_needing_learning(embeddings.model_id(), embeddings.dimension(), 100)
            .await
        {
            Ok(candidates) => candidates,
            Err(error) => {
                warn!(?error, "读取待回填表情包失败");
                return;
            }
        };
        let total = candidates.len();
        let mut completed = 0usize;
        for candidate in candidates {
            match state
                .media_learning
                .claim_sticker_learning(
                    candidate.chat_id,
                    &candidate.file_unique_id,
                    embeddings.model_id(),
                    embeddings.dimension(),
                )
                .await
            {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    warn!(?error, chat_id = candidate.chat_id, "认领表情包回填失败");
                    continue;
                }
            }
            let result = async {
                let bytes = crate::media::download_limited(
                    &bot,
                    &FileId(candidate.file_id.clone()),
                    state.config.agent.media_max_bytes,
                )
                .await?;
                let embedding = embeddings.embed_image(&bytes).await?;
                let description = sticker_metadata_description(
                    candidate.emoji.as_deref(),
                    candidate.set_name.as_deref(),
                );
                state
                    .media_learning
                    .complete_sticker_learning(
                        candidate.chat_id,
                        &candidate.file_unique_id,
                        &description,
                        embeddings.model_id(),
                        &embedding,
                    )
                    .await
            }
            .await;
            match result {
                Ok(()) => completed += 1,
                Err(error) => {
                    mark_sticker_learning_failed(
                        &state,
                        candidate.chat_id,
                        &candidate.file_unique_id,
                        &error,
                    )
                    .await;
                    warn!(
                        ?error,
                        chat_id = candidate.chat_id,
                        file_unique_id = %candidate.file_unique_id,
                        "表情包启动回填失败，保留为可重试"
                    );
                }
            }
        }
        info!(total, completed, "Chinese-CLIP 表情包启动回填完成");
    });
}

async fn claim_sticker_semantic_learning(
    state: &AppState,
    chat_id: i64,
    file_unique_id: &str,
) -> bool {
    let Some(embeddings) = state.sticker_embeddings.as_ref() else {
        return false;
    };
    match state
        .media_learning
        .claim_sticker_learning(
            chat_id,
            file_unique_id,
            embeddings.model_id(),
            embeddings.dimension(),
        )
        .await
    {
        Ok(claimed) => claimed,
        Err(error) => {
            warn!(?error, chat_id, "认领表情包语义学习任务失败");
            false
        }
    }
}

fn spawn_sticker_semantic_learning(
    bot: Bot,
    msg: Message,
    state: AppState,
    chat_id: i64,
    file_unique_id: String,
) {
    tokio::spawn(async move {
        match learn_sticker_semantics(&bot, &msg, &state, chat_id, &file_unique_id).await {
            Ok(()) => info!(chat_id, "Chinese-CLIP 表情包图像向量学习完成"),
            Err(error) => {
                mark_sticker_learning_failed(&state, chat_id, &file_unique_id, &error).await;
                warn!(?error, chat_id, "后台表情包语义学习失败");
            }
        }
    });
}

async fn learn_sticker_semantics(
    bot: &Bot,
    msg: &Message,
    state: &AppState,
    chat_id: i64,
    file_unique_id: &str,
) -> anyhow::Result<()> {
    let embeddings = state
        .sticker_embeddings
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Chinese-CLIP 贴纸编码器未启用"))?;
    let bytes =
        crate::media::download_sticker_image(bot, msg, state.config.agent.media_max_bytes).await?;
    let embedding = embeddings.embed_image(&bytes).await?;
    let sticker = msg
        .sticker()
        .ok_or_else(|| anyhow::anyhow!("消息不含表情包"))?;
    let description =
        sticker_metadata_description(sticker.emoji.as_deref(), sticker.set_name.as_deref());
    state
        .media_learning
        .complete_sticker_learning(
            chat_id,
            file_unique_id,
            &description,
            embeddings.model_id(),
            &embedding,
        )
        .await?;
    Ok(())
}

fn sticker_metadata_description(emoji: Option<&str>, set_name: Option<&str>) -> String {
    match (emoji, set_name) {
        (Some(emoji), Some(set_name)) => format!("Telegram 表情包；emoji={emoji}；set={set_name}"),
        (Some(emoji), None) => format!("Telegram 表情包；emoji={emoji}"),
        (None, Some(set_name)) => format!("Telegram 表情包；set={set_name}"),
        (None, None) => "Telegram 表情包".to_string(),
    }
}

async fn mark_sticker_learning_failed(
    state: &AppState,
    chat_id: i64,
    file_unique_id: &str,
    error: &anyhow::Error,
) {
    if let Err(store_error) = state
        .media_learning
        .fail_sticker_learning(chat_id, file_unique_id, &error.to_string())
        .await
    {
        warn!(?store_error, chat_id, "保存表情包语义学习失败状态失败");
    }
}

async fn load_trusted_chat_context(
    bot: &Bot,
    chat_id: ChatId,
    title: Option<String>,
    bot_user_id: UserId,
    requester_user_id: UserId,
    requester_is_anonymous_admin: bool,
) -> TrustedChatContext {
    let (bot_result, requester_result) = if requester_is_anonymous_admin {
        (bot.get_chat_member(chat_id, bot_user_id).await, None)
    } else {
        let (bot_result, requester_result) = tokio::join!(
            bot.get_chat_member(chat_id, bot_user_id),
            bot.get_chat_member(chat_id, requester_user_id)
        );
        (bot_result, Some(requester_result))
    };

    let (bot_admin_state, bot_can_delete_messages, bot_can_restrict_members) = match bot_result {
        Ok(member) => bot_permission_snapshot(&member.kind),
        Err(error) => {
            warn!(
                ?error,
                chat_id = chat_id.0,
                "查询 Bot 群权限失败，按 unknown 继续"
            );
            (AdminState::Unknown, None, None)
        }
    };
    let requester_admin_state = if requester_is_anonymous_admin {
        AdminState::Administrator
    } else {
        match requester_result {
            Some(Ok(member)) => admin_state(&member.kind),
            Some(Err(error)) => {
                warn!(
                    ?error,
                    chat_id = chat_id.0,
                    user_id = requester_user_id.0,
                    "查询请求者群权限失败，按 unknown 继续"
                );
                AdminState::Unknown
            }
            None => AdminState::Unknown,
        }
    };

    TrustedChatContext {
        title,
        bot_admin_state,
        bot_can_delete_messages,
        bot_can_restrict_members,
        requester_admin_state,
    }
}

fn admin_state(kind: &ChatMemberKind) -> AdminState {
    match kind {
        ChatMemberKind::Owner(_) => AdminState::Owner,
        ChatMemberKind::Administrator(_) => AdminState::Administrator,
        _ => AdminState::NonAdministrator,
    }
}

fn bot_permission_snapshot(kind: &ChatMemberKind) -> (AdminState, Option<bool>, Option<bool>) {
    match kind {
        ChatMemberKind::Owner(_) => (AdminState::Owner, Some(true), Some(true)),
        ChatMemberKind::Administrator(admin) => (
            AdminState::Administrator,
            Some(admin.can_delete_messages),
            Some(admin.can_restrict_members),
        ),
        _ => (AdminState::NonAdministrator, Some(false), Some(false)),
    }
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

#[cfg(test)]
mod trusted_chat_tests {
    use super::*;
    use teloxide::types::{Administrator, Owner};

    #[test]
    fn maps_owner_and_non_admin_states() {
        let owner = ChatMemberKind::Owner(Owner {
            custom_title: None,
            is_anonymous: false,
        });
        assert_eq!(admin_state(&owner), AdminState::Owner);
        assert_eq!(
            bot_permission_snapshot(&owner),
            (AdminState::Owner, Some(true), Some(true))
        );
        assert_eq!(
            admin_state(&ChatMemberKind::Left),
            AdminState::NonAdministrator
        );
        assert_eq!(
            bot_permission_snapshot(&ChatMemberKind::Left),
            (AdminState::NonAdministrator, Some(false), Some(false))
        );
    }

    #[test]
    fn preserves_individual_bot_admin_permissions() {
        let administrator = ChatMemberKind::Administrator(Administrator {
            custom_title: None,
            is_anonymous: false,
            can_be_edited: false,
            can_manage_chat: true,
            can_change_info: false,
            can_post_messages: false,
            can_edit_messages: false,
            can_delete_messages: true,
            can_post_stories: false,
            can_edit_stories: false,
            can_delete_stories: false,
            can_manage_video_chats: false,
            can_invite_users: false,
            can_restrict_members: false,
            can_pin_messages: false,
            can_manage_topics: false,
            can_promote_members: false,
        });

        assert_eq!(admin_state(&administrator), AdminState::Administrator);
        assert_eq!(
            bot_permission_snapshot(&administrator),
            (AdminState::Administrator, Some(true), Some(false))
        );
    }

    #[test]
    fn memory_signals_trigger_without_user_commands() {
        assert!(has_personal_memory_signal("其实我更喜欢短一点的回答"));
        assert!(has_personal_memory_signal("以后叫我阿七"));
        assert!(!has_personal_memory_signal("Rust 的生命周期怎么理解"));
    }

    #[test]
    fn cue_teaching_counts_as_memory_signal() {
        assert!(has_personal_memory_signal("以后有人说「下雨了」你就接「带伞了吗猪」"));
        assert!(has_personal_memory_signal("以后有人刷下雨了，你就接带伞了吗猪"));
    }

    #[test]
    fn create_cue_extraction_skips_personal_memory() {
        let extraction = MemoryExtraction {
            action: MemoryExtractionAction::CreateCue {
                trigger: "下雨了".into(),
                reply: "带伞了吗猪".into(),
            },
            scope: MemoryExtractionScope::Session,
            key: String::new(),
            kind: String::new(),
            content: String::new(),
            confidence: 0.95,
            tags: Vec::new(),
            valid_from: None,
        };
        assert!(memory_mutation(extraction, -100, 0.82).is_none());
    }

    #[test]
    fn relationship_memory_is_forced_into_current_chat_scope() {
        let mutation = memory_mutation(
            MemoryExtraction {
                action: MemoryExtractionAction::Upsert,
                scope: MemoryExtractionScope::Global,
                key: "relationship.running_joke".into(),
                kind: "relationship".into(),
                content: "在本群把周一叫副本重置日".into(),
                confidence: 0.95,
                tags: Vec::new(),
                valid_from: None,
            },
            -100,
            0.82,
        )
        .expect("mutation");
        assert!(matches!(
            mutation,
            PersonalMemoryMutation::Upsert {
                scope_chat_id: -100,
                ..
            }
        ));
    }

    #[test]
    fn low_confidence_memory_is_dropped_silently() {
        let mutation = memory_mutation(
            MemoryExtraction {
                action: MemoryExtractionAction::Upsert,
                scope: MemoryExtractionScope::Global,
                key: "interest.rust".into(),
                kind: "interest".into(),
                content: "长期关注 Rust".into(),
                confidence: 0.6,
                tags: Vec::new(),
                valid_from: None,
            },
            1,
            0.82,
        );
        assert!(mutation.is_none());
    }
}
