use anyhow::{Context, Result};
use rmiobot_agent::LlmRuntime;
use rmiobot_config::AppConfig;
use rmiobot_ml::{build_follow_up_judge, ChineseClipOnnx, StickerEmbeddingModel};
use rmiobot_pipeline::ChatPipeline;
use rmiobot_spam::BayesSpamConfig as SpamRuntimeConfig;
use rmiobot_storage::{
    connect_all, BayesStore, BotGuardRepo, ConversationStore, CueStore, GroupSettingsRepo,
    MessageCacheStore, ModerationRecordsRepo, PersonalMemoryStore, ProactiveStore, SelfMemoryStore,
    SessionSettingsRepo, SpamWarningsRepo,
};
use std::sync::Arc;
use teloxide::prelude::*;
use tracing::{error, info, warn};

mod agent_runtime;
mod cue;
mod handlers;
mod health;
mod history;
mod media;
mod menu_session;
mod present;
mod proactive;
mod reaction;
mod rag;
mod runtime;
mod spam;
mod state;
mod sticker;
mod throttle;

use state::AppState;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,rmiobot=debug".into()),
        )
        .init();

    let config = Arc::new(AppConfig::load().context("加载 config/settings.toml 失败")?);
    config
        .validate()
        .map_err(|e| anyhow::anyhow!(e))
        .context("配置校验失败")?;
    if std::env::args().any(|arg| arg == "--check-config") {
        info!(
            mode = %config.runtime.mode,
            agent = config.agent.enabled,
            tools = config.agent.tools.enabled,
            streaming = config.agent.streaming,
            models = config.agent.models.len(),
            "配置校验通过（未连接外部服务）"
        );
        return Ok(());
    }
    let args = std::env::args().collect::<Vec<_>>();
    if args.iter().any(|arg| arg == "--check-sticker-embedding") {
        if !config.ml.sticker_embeddings.enabled {
            return Err(anyhow::anyhow!(
                "ml.sticker_embeddings.enabled=false，无法执行模型自检"
            ));
        }
        let model = ChineseClipOnnx::from_config(&config.ml.sticker_embeddings)
            .await
            .context("Chinese-CLIP 贴纸图文编码器自检初始化失败")?;
        let vector = model
            .embed_text("开心地回应群友")
            .await
            .context("Chinese-CLIP 中文查询自检失败")?;
        println!(
            "ok model={} dimension={} values={}",
            model.model_id(),
            model.dimension(),
            vector.len()
        );
        return Ok(());
    }
    if let Some(index) = args.iter().position(|arg| arg == "--resolve-username") {
        let username = args
            .get(index + 1)
            .ok_or_else(|| anyhow::anyhow!("--resolve-username 后必须提供 @username"))?;
        let bot_token = config
            .telegram_token()
            .map_err(|error| anyhow::anyhow!(error))?;
        match agent_runtime::resolve_username_diagnostic(&config.agent.tools, bot_token, username)
            .await
            .map_err(anyhow::Error::msg)?
        {
            Some(user_id) => println!("{user_id}"),
            None => println!("not_found"),
        }
        return Ok(());
    }
    let _instance_lock = runtime::InstanceLock::acquire(&config.runtime.lock_file)?;
    let health_server = health::HealthServer::start(&config.health).await?;
    if let Some(server) = &health_server {
        info!(address = %server.address(), "health server listening");
    }

    let pools = connect_all(&config.database_url, &config.bayes_database_url)
        .await
        .context("数据库连接失败")?;

    let groups = GroupSettingsRepo::new(pools.main.clone());
    let warnings = SpamWarningsRepo::new(pools.main.clone());
    let moderation = ModerationRecordsRepo::new(pools.main.clone());
    let bot_guard = BotGuardRepo::new(pools.main.clone());
    bot_guard
        .load_whitelist_cache()
        .await
        .context("bot_guard 白名单加载失败")?;

    let spam_cfg = SpamRuntimeConfig {
        enabled: config.bayes_spam.enabled,
        probability_threshold: config.bayes_spam.probability_threshold,
        chinese_space_threshold: config.bayes_spam.chinese_space_threshold,
        short_message_word_threshold: config.bayes_spam.short_message_word_threshold,
    };
    let bayes = BayesStore::new(pools.bayes, spam_cfg);
    bayes.ensure_ready(0).await.context("bayes 初始化失败")?;

    let conversations = ConversationStore::new(pools.main.clone());
    let personal_memories = PersonalMemoryStore::new(pools.main.clone());
    let self_memories = SelfMemoryStore::new(pools.main.clone());
    let message_cache = MessageCacheStore::new(pools.main.clone());
    let media_learning = rmiobot_storage::MediaLearningStore::new(pools.main.clone());
    let sessions = SessionSettingsRepo::new(pools.main.clone());
    let cues = CueStore::new(pools.main.clone());
    let cue_provider = cue::StorageCueProvider::new(cues.clone());
    let rag = rag::RagRuntime::build(config.as_ref(), pools.main.clone())
        .await
        .context("RAG 运行时初始化失败")?;
    let sticker_embeddings: Option<Arc<dyn StickerEmbeddingModel>> =
        if config.ml.sticker_embeddings.enabled {
            let model = ChineseClipOnnx::from_config(&config.ml.sticker_embeddings)
                .await
                .context("Chinese-CLIP 贴纸图文编码器初始化失败")?;
            info!(
                model_id = model.model_id(),
                dimension = model.dimension(),
                "Chinese-CLIP 贴纸图文编码器已初始化"
            );
            Some(Arc::new(model))
        } else {
            None
        };
    let bot_token = config
        .telegram_token()
        .map_err(|error| anyhow::anyhow!(error))?;
    let bot = Bot::new(bot_token);
    let history_provider = Arc::new(history::StorageHistory::new(
        conversations.clone(),
        message_cache.clone(),
        rag.clone(),
    ));
    let moderation_runtime = Arc::new(
        agent_runtime::TelegramModerationRuntime::new(
            bot.clone(),
            warnings.clone(),
            groups.clone(),
            moderation.clone(),
            message_cache.clone(),
            config.agent.tools.clone(),
            bot_token,
        )
        .await
        .map_err(anyhow::Error::msg)?,
    );
    // [sticker].enabled=false 时不注册 runtime，Agent 侧就不会出现 send_sticker 工具，
    // 与关闭前的行为完全一致。
    let sticker_runtime: Option<Arc<dyn rmiobot_agent::StickerRuntime>> =
        if config.sticker.enabled {
            Some(Arc::new(agent_runtime::TelegramStickerRuntime::new(
                bot.clone(),
                media_learning.clone(),
                sticker_embeddings.clone(),
                config.agent.tools.sticker_min_ready_count,
                config.sticker.no_repeat_hours,
            )))
        } else {
            info!("[sticker].enabled=false，send_sticker 工具不注册");
            None
        };
    let model_selector = Arc::new(history::StorageModelSelector::new(
        sessions.clone(),
        groups.clone(),
    ));
    let personal_memory_provider = Arc::new(history::StoragePersonalMemory::new(
        personal_memories.clone(),
        self_memories.clone(),
        config.personal_memory.clone(),
    ));
    let llm = LlmRuntime::new(config.agent.clone(), model_selector);
    let invoker = llm.build_chat_invoker(
        config.performance.clone(),
        history_provider,
        personal_memory_provider,
        moderation_runtime,
        sticker_runtime,
        Some(cue_provider),
    );
    let judge = build_follow_up_judge(&config.ml);
    let pipeline = Arc::new(ChatPipeline::with_bayes_detector(
        config.as_ref(),
        invoker,
        judge,
        bayes.detector(),
    ));

    let state = AppState {
        config: Arc::clone(&config),
        llm,
        pipeline,
        bot_conversations: Arc::new(rmiobot_pipeline::BotConversationStore::new()),
        groups,
        bayes,
        warnings,
        moderation,
        bot_guard: bot_guard.clone(),
        conversations,
        personal_memories,
        message_cache,
        media_learning,
        sticker_embeddings,
        rag,
        sessions,
        cues,
        throttle: Arc::new(throttle::ChatThrottle::new()),
        menu_sessions: Arc::new(menu_session::MenuSessionManager::new()),
    };

    handlers::message::spawn_sticker_embedding_backfill(bot.clone(), state.clone());

    // 主动搭话：群里安静太久时偶尔插一句。默认关闭；enabled=false 时后台只 sleep，
    // 不做任何数据库查询（见 proactive::tick 的首个分支）。
    {
        let gateway = proactive::RuntimeGateway::new(
            bot.clone(),
            state.llm.clone(),
            ProactiveStore::new(pools.main.clone()),
            config.performance.clone(),
            config.agent.reply_max_chars,
            config.agent.streaming,
        );
        proactive::spawn_loop(gateway, config.proactive.clone());
    }

    // 启动时清理过期接梗；失败只记日志，不影响启动。
    {
        let cues = state.cues.clone();
        tokio::spawn(async move {
            match cues.purge_expired().await {
                Ok(removed) if removed > 0 => info!(removed, "已清理过期接梗"),
                Ok(_) => {}
                Err(error) => warn!(?error, "清理过期接梗失败"),
            }
        });
    }

    info!("RmioBot 启动中…");
    handlers::commands::register_menu(bot.clone());
    handlers::bot_guard::rearm_pending_on_startup(bot.clone(), bot_guard, config.bot_guard.clone())
        .await
        .context("bot_guard rearm 失败")?;
    if let Some(server) = &health_server {
        server.mark_ready();
    }

    let handler = dptree::entry()
        .branch(
            Update::filter_chat_member().endpoint(handlers::bot_guard::handle_chat_member_update),
        )
        .branch(
            Update::filter_message()
                .filter(|message: Message| {
                    handlers::service_messages::is_deletable_service(&message)
                })
                .endpoint(handlers::service_messages::handle_service_message),
        )
        .branch(
            Update::filter_message()
                .filter(|msg: Message| !msg.text().is_some_and(|t| t.starts_with('/')))
                .endpoint(handlers::message::handle_chat_message),
        )
        .branch(
            Update::filter_message()
                .filter(|msg: Message| msg.text().is_some_and(|t| t.starts_with('/')))
                .endpoint(handlers::commands::handle_command),
        )
        .branch(
            Update::filter_callback_query()
                .filter(|query: CallbackQuery| handlers::menu::is_menu_callback(&query))
                .endpoint(handlers::menu::handle_callback),
        )
        .branch(
            Update::filter_callback_query()
                .filter(|query: CallbackQuery| handlers::config::is_config_callback(&query))
                .endpoint(handlers::config::handle_callback),
        )
        .branch(Update::filter_callback_query().endpoint(handlers::menu::handle_unknown_callback));

    let mut dispatcher = Dispatcher::builder(bot.clone(), handler)
        .dependencies(dptree::deps![state])
        .enable_ctrlc_handler()
        .build();
    let listener = teloxide::update_listeners::polling_default(bot).await;
    let polling_health = health_server.as_ref().map(health::HealthServer::reporter);
    let listener_error_handler = Arc::new(move |listener_error| {
        let polling_health = polling_health.clone();
        async move {
            if let Some(reporter) = polling_health {
                reporter.mark_polling_error();
            }
            let detail = format!("{listener_error:?}");
            if detail.contains("TerminatedByOtherGetUpdates") {
                error!(
                    ?listener_error,
                    "Telegram polling 被同 Token 的其他实例抢占"
                );
            } else {
                warn!(?listener_error, "Telegram update listener 暂时失败");
            }
        }
    });
    dispatcher
        .dispatch_with_listener(listener, listener_error_handler)
        .await;

    Ok(())
}
