use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub telegram: TelegramConfig,
    #[serde(default)]
    pub owners: Vec<i64>,
    #[serde(default = "default_lang")]
    pub lang: String,
    #[serde(default = "default_database_url")]
    pub database_url: String,
    #[serde(default = "default_bayes_database_url")]
    pub bayes_database_url: String,
    #[serde(default)]
    pub agent: AgentConfig,
    #[serde(default)]
    pub ml: MlConfig,
    #[serde(default)]
    pub rag: RagConfig,
    #[serde(default)]
    pub personal_memory: PersonalMemoryConfig,
    #[serde(default)]
    pub performance: PerformanceConfig,
    #[serde(default)]
    pub reaction: ReactionConfig,
    #[serde(default)]
    pub proactive: ProactiveConfig,
    #[serde(default)]
    pub sticker: StickerConfig,
    #[serde(default)]
    pub bayes_spam: BayesSpamConfig,
    #[serde(default)]
    pub bot_guard: BotGuardConfig,
    #[serde(default)]
    pub health: HealthConfig,
    #[serde(default)]
    pub runtime: RuntimeConfig,
}

/// 按 Telegram user_id 隔离的用户卡，以及按 chat_id + user_id 隔离的关系记忆。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonalMemoryConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_memory_review_interval")]
    pub review_interval_turns: u32,
    #[serde(default = "default_memory_global_prompt_chars")]
    pub global_prompt_max_chars: usize,
    #[serde(default = "default_memory_chat_prompt_chars")]
    pub chat_prompt_max_chars: usize,
    #[serde(default = "default_memory_max_entries")]
    pub max_entries_per_scope: u32,
    #[serde(default = "default_memory_min_confidence")]
    pub min_confidence: f64,
    #[serde(default = "default_memory_extraction_timeout")]
    pub extraction_timeout_sec: u64,
}

impl Default for PersonalMemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            review_interval_turns: default_memory_review_interval(),
            global_prompt_max_chars: default_memory_global_prompt_chars(),
            chat_prompt_max_chars: default_memory_chat_prompt_chars(),
            max_entries_per_scope: default_memory_max_entries(),
            min_confidence: default_memory_min_confidence(),
            extraction_timeout_sec: default_memory_extraction_timeout(),
        }
    }
}

fn default_memory_review_interval() -> u32 {
    5
}

fn default_memory_global_prompt_chars() -> usize {
    600
}

fn default_memory_chat_prompt_chars() -> usize {
    800
}

fn default_memory_max_entries() -> u32 {
    12
}

fn default_memory_min_confidence() -> f64 {
    0.82
}

fn default_memory_extraction_timeout() -> u64 {
    15
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelegramConfig {
    /// Telegram BotFather token。生产环境应使用 `env:TELEGRAM_BOT_TOKEN` 引用。
    #[serde(default)]
    pub token: String,
}

fn default_lang() -> String {
    "zh-CN".to_string()
}

fn default_database_url() -> String {
    "sqlite://data/rmiobot.db?mode=rwc".to_string()
}

fn default_bayes_database_url() -> String {
    "sqlite://data/bayes_spam.db?mode=rwc".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 全局系统提示词；支持 {{bot_nickname}} 和 {{chat_type}} 占位符。
    #[serde(default = "default_system_prompt")]
    pub system_prompt: String,
    #[serde(default = "default_model")]
    pub default_model: String,
    /// 兼容旧配置；模型选择现为唯一入口，不再用固定工具模型覆盖用户选择。
    #[serde(default)]
    pub tool_model: String,
    /// 对话失败后的统一候选列表；工具模式同样使用，并按模型能力决定是否启用工具。
    #[serde(default)]
    pub fallback_models: Vec<String>,
    #[serde(default)]
    pub models: Vec<AgentModelConfig>,
    #[serde(default)]
    pub vision_model: String,
    #[serde(default = "default_transcription_model")]
    pub transcription_model: String,
    #[serde(default = "default_media_max_bytes")]
    pub media_max_bytes: usize,
    #[serde(default = "default_image_moderation_confidence")]
    pub image_moderation_confidence: f64,
    #[serde(default = "default_messages_threshold")]
    pub messages_threshold: u32,
    /// 单次对话生成的最大 token 数，防止上游模型失控输出。
    #[serde(default = "default_max_output_tokens")]
    pub max_output_tokens: u32,
    /// 采样温度；不设置(None)则不发送该字段，沿用上游默认值。
    #[serde(default)]
    pub temperature: Option<f32>,
    /// 接受并保存的单条模型回复最大字符数。
    #[serde(default = "default_max_output_chars")]
    pub max_output_chars: usize,
    /// 发送前把回复截断到的字符上限（照抄大肥鱼 `limited()`）。
    /// 只影响「发出去的长度」：不参与模型请求参数，也不改变 `max_output_chars` 的输出守卫语义。
    #[serde(default = "default_reply_max_chars")]
    pub reply_max_chars: usize,
    /// 注入模型的历史消息总字符预算，从最新消息向前保留。
    #[serde(default = "default_history_max_chars")]
    pub history_max_chars: usize,
    /// 渲染后的全局基础人格最大字符数。
    #[serde(default = "default_system_prompt_max_chars")]
    pub system_prompt_max_chars: usize,
    /// 群级 `/prompt` 附加人设的防御性字符上限。
    #[serde(default = "default_session_prompt_max_chars")]
    pub session_prompt_max_chars: usize,
    /// 当前用户消息进入模型前的最大字符数。
    #[serde(default = "default_message_max_chars")]
    pub message_max_chars: usize,
    /// Telegram 被引用消息正文进入模型前的最大字符数。
    #[serde(default = "default_reply_context_max_chars")]
    pub reply_context_max_chars: usize,
    #[serde(default = "default_true")]
    pub streaming: bool,
    #[serde(default = "default_true")]
    pub follow_up_enabled: bool,
    #[serde(default = "default_follow_up_window")]
    pub follow_up_window_sec: u64,
    #[serde(default = "default_true")]
    pub follow_up_llm_judge: bool,
    /// 新版多 Provider 配置。为空时完全沿用 `backend`，保持旧配置兼容。
    #[serde(default)]
    pub providers: Vec<AgentProviderConfig>,
    #[serde(default)]
    pub provider_routing: ProviderRoutingConfig,
    /// 旧版单 Provider 配置，同时也是未指定 provider 的模型的默认 Provider。
    #[serde(default)]
    pub backend: AgentProviderConfig,
    #[serde(default)]
    pub tools: AgentToolsConfig,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            system_prompt: default_system_prompt(),
            default_model: default_model(),
            tool_model: String::new(),
            fallback_models: Vec::new(),
            models: Vec::new(),
            vision_model: String::new(),
            transcription_model: default_transcription_model(),
            media_max_bytes: default_media_max_bytes(),
            image_moderation_confidence: default_image_moderation_confidence(),
            messages_threshold: default_messages_threshold(),
            max_output_tokens: default_max_output_tokens(),
            temperature: None,
            max_output_chars: default_max_output_chars(),
            reply_max_chars: default_reply_max_chars(),
            history_max_chars: default_history_max_chars(),
            system_prompt_max_chars: default_system_prompt_max_chars(),
            session_prompt_max_chars: default_session_prompt_max_chars(),
            message_max_chars: default_message_max_chars(),
            reply_context_max_chars: default_reply_context_max_chars(),
            streaming: true,
            follow_up_enabled: true,
            follow_up_window_sec: default_follow_up_window(),
            follow_up_llm_judge: true,
            providers: Vec::new(),
            provider_routing: ProviderRoutingConfig::default(),
            backend: AgentProviderConfig::default(),
            tools: AgentToolsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentModelConfig {
    /// 菜单、数据库和 fallback_models 使用的稳定逻辑 ID。
    pub id: String,
    /// 目标 Provider 名；为空时绑定旧版 `agent.backend.name`。
    #[serde(default)]
    pub provider: String,
    /// 实际发送给上游的模型 ID；为空时使用逻辑 `id`。
    #[serde(default)]
    pub upstream_id: String,
    #[serde(default)]
    pub label: String,
    /// 是否支持视觉输入。**默认 true**：所有模型默认视为可接受图片输入。
    /// 个别确实不支持图片的模型（如纯代码模型）可显式写 `vision = false` 关闭。
    #[serde(default = "default_true")]
    pub vision: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentToolsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_max_tool_rounds")]
    pub max_iterations: u32,
    #[serde(default = "default_true")]
    pub websearch_enabled: bool,
    #[serde(default = "default_true")]
    pub webfetch_enabled: bool,
    #[serde(default)]
    pub websearch_url: String,
    #[serde(default)]
    pub websearch_api_key: String,
    #[serde(default = "default_websearch_max_results")]
    pub websearch_max_results: u32,
    #[serde(default = "default_true")]
    pub weather_enabled: bool,
    #[serde(default = "default_weather_geocoding_url")]
    pub weather_geocoding_url: String,
    #[serde(default = "default_weather_forecast_url")]
    pub weather_forecast_url: String,
    #[serde(default)]
    pub firecrawl_enabled: bool,
    #[serde(default = "default_firecrawl_url")]
    pub firecrawl_url: String,
    #[serde(default)]
    pub firecrawl_api_key: String,
    #[serde(default = "default_true")]
    pub group_history_enabled: bool,
    /// 完成 Chinese-CLIP 图像向量的群贴纸达到此数量后才暴露发送工具。
    #[serde(default = "default_sticker_min_ready_count")]
    pub sticker_min_ready_count: u32,
    /// 可选的内嵌 MTProto username resolver；仅返回候选 user_id，群成员身份仍由 Bot API 校验。
    #[serde(default)]
    pub member_resolver_api_id: i32,
    #[serde(default)]
    pub member_resolver_api_hash: String,
}

impl Default for AgentToolsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_iterations: default_max_tool_rounds(),
            websearch_enabled: true,
            webfetch_enabled: true,
            websearch_url: String::new(),
            websearch_api_key: String::new(),
            websearch_max_results: default_websearch_max_results(),
            weather_enabled: true,
            weather_geocoding_url: default_weather_geocoding_url(),
            weather_forecast_url: default_weather_forecast_url(),
            firecrawl_enabled: false,
            firecrawl_url: default_firecrawl_url(),
            firecrawl_api_key: String::new(),
            group_history_enabled: true,
            sticker_min_ready_count: default_sticker_min_ready_count(),
            member_resolver_api_id: 0,
            member_resolver_api_hash: String::new(),
        }
    }
}

fn default_websearch_max_results() -> u32 {
    5
}

fn default_sticker_min_ready_count() -> u32 {
    1
}

fn default_weather_geocoding_url() -> String {
    "https://geocoding-api.open-meteo.com/v1/search".to_string()
}

fn default_weather_forecast_url() -> String {
    "https://api.open-meteo.com/v1/forecast".to_string()
}

fn default_firecrawl_url() -> String {
    "https://api.firecrawl.dev/v2/search".to_string()
}

fn default_max_tool_rounds() -> u32 {
    3
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentProviderConfig {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_api_type")]
    pub api_type: String,
    /// 数字越小优先级越高；旧 backend 默认 0，因此自然保持第一顺位。
    #[serde(default = "default_provider_priority")]
    pub priority: u32,
}

fn default_api_type() -> String {
    "chat_completions".to_string()
}

fn default_provider_priority() -> u32 {
    0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderRoutingConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_provider_attempts")]
    pub max_provider_attempts: u32,
    #[serde(default = "default_failure_threshold")]
    pub timeout_failure_threshold: u32,
    #[serde(default = "default_failure_threshold")]
    pub server_error_failure_threshold: u32,
    #[serde(default = "default_cooldown_429")]
    pub cooldown_429_sec: u64,
    #[serde(default = "default_cooldown_timeout")]
    pub cooldown_timeout_sec: u64,
    #[serde(default = "default_cooldown_5xx")]
    pub cooldown_5xx_sec: u64,
    #[serde(default = "default_max_cooldown")]
    pub max_cooldown_sec: u64,
    #[serde(default = "default_half_open_after")]
    pub half_open_after_sec: u64,
}

impl Default for ProviderRoutingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_provider_attempts: default_provider_attempts(),
            timeout_failure_threshold: default_failure_threshold(),
            server_error_failure_threshold: default_failure_threshold(),
            cooldown_429_sec: default_cooldown_429(),
            cooldown_timeout_sec: default_cooldown_timeout(),
            cooldown_5xx_sec: default_cooldown_5xx(),
            max_cooldown_sec: default_max_cooldown(),
            half_open_after_sec: default_half_open_after(),
        }
    }
}

fn default_provider_attempts() -> u32 {
    3
}

fn default_failure_threshold() -> u32 {
    2
}

fn default_cooldown_429() -> u64 {
    60
}

fn default_cooldown_timeout() -> u64 {
    20
}

fn default_cooldown_5xx() -> u64 {
    30
}

fn default_max_cooldown() -> u64 {
    600
}

fn default_half_open_after() -> u64 {
    30
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MlConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_device")]
    pub device: String,
    #[serde(default = "default_models_dir")]
    pub models_dir: String,
    #[serde(default)]
    pub follow_up_judge: MlFollowUpJudgeConfig,
    #[serde(default)]
    pub embeddings: MlEmbeddingsConfig,
    #[serde(default)]
    pub sticker_embeddings: MlStickerEmbeddingsConfig,
}

impl Default for MlConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            device: default_device(),
            models_dir: default_models_dir(),
            follow_up_judge: MlFollowUpJudgeConfig::default(),
            embeddings: MlEmbeddingsConfig::default(),
            sticker_embeddings: MlStickerEmbeddingsConfig::default(),
        }
    }
}

/// 独立于 RAG 的贴纸图文双编码器配置。
///
/// Chinese-CLIP 的图片和中文文本必须由同一组权重编码，不能与通用文本
/// embedding 混用。模型文件由部署脚本准备，不提交到仓库。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MlStickerEmbeddingsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_sticker_embedding_model")]
    pub model_id: String,
    #[serde(default = "default_sticker_image_model_path")]
    pub image_model_path: String,
    #[serde(default = "default_sticker_text_model_path")]
    pub text_model_path: String,
    #[serde(default = "default_sticker_vocab_path")]
    pub vocab_path: String,
    #[serde(default = "default_onnxruntime_library_path")]
    pub runtime_library_path: String,
    #[serde(default = "default_sticker_embedding_dimension")]
    pub dimension: usize,
    #[serde(default = "default_sticker_embedding_context_length")]
    pub context_length: usize,
    #[serde(default = "default_sticker_embedding_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_sticker_embedding_threads")]
    pub intra_threads: usize,
}

impl Default for MlStickerEmbeddingsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model_id: default_sticker_embedding_model(),
            image_model_path: default_sticker_image_model_path(),
            text_model_path: default_sticker_text_model_path(),
            vocab_path: default_sticker_vocab_path(),
            runtime_library_path: default_onnxruntime_library_path(),
            dimension: default_sticker_embedding_dimension(),
            context_length: default_sticker_embedding_context_length(),
            timeout_ms: default_sticker_embedding_timeout_ms(),
            intra_threads: default_sticker_embedding_threads(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MlEmbeddingsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_embedding_provider")]
    pub provider: String,
    #[serde(default = "default_embedding_model")]
    pub model_id: String,
    #[serde(default = "default_embedding_dimension")]
    pub dimension: usize,
    #[serde(default = "default_embedding_batch_size")]
    pub batch_size: usize,
    #[serde(default = "default_embedding_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_embedding_query_input_type")]
    pub query_input_type: String,
    #[serde(default = "default_embedding_document_input_type")]
    pub document_input_type: String,
}

impl Default for MlEmbeddingsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: default_embedding_provider(),
            model_id: default_embedding_model(),
            dimension: default_embedding_dimension(),
            batch_size: default_embedding_batch_size(),
            timeout_ms: default_embedding_timeout_ms(),
            query_input_type: default_embedding_query_input_type(),
            document_input_type: default_embedding_document_input_type(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RagConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_rag_backend")]
    pub backend: String,
    #[serde(default = "default_true")]
    pub sqlite_vec_fallback: bool,
    #[serde(default = "default_rag_index_path")]
    pub turbovec_index_path: String,
    #[serde(default = "default_rag_bit_width")]
    pub turbovec_bit_width: usize,
    #[serde(default = "default_rag_top_k")]
    pub top_k: u32,
    #[serde(default = "default_rag_max_messages")]
    pub max_messages_per_chat: u32,
    #[serde(default = "default_rag_worker_interval")]
    pub worker_interval_ms: u64,
}

impl Default for RagConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            backend: default_rag_backend(),
            sqlite_vec_fallback: true,
            turbovec_index_path: default_rag_index_path(),
            turbovec_bit_width: default_rag_bit_width(),
            top_k: default_rag_top_k(),
            max_messages_per_chat: default_rag_max_messages(),
            worker_interval_ms: default_rag_worker_interval(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MlFollowUpJudgeConfig {
    #[serde(default = "default_judge_model")]
    pub model_id: String,
    #[serde(default = "default_judge_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_judge_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_true")]
    pub fail_open: bool,
}

impl Default for MlFollowUpJudgeConfig {
    fn default() -> Self {
        Self {
            model_id: default_judge_model(),
            max_tokens: default_judge_max_tokens(),
            timeout_ms: default_judge_timeout_ms(),
            fail_open: true,
        }
    }
}

/// 群消息随机表情回应。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReactionConfig {
    /// 总开关。
    #[serde(default)]
    pub enabled: bool,
    /// 单条群消息被点表情的概率（0.0 - 1.0）。
    #[serde(default = "default_reaction_probability")]
    pub probability: f64,
    /// 候选表情（必须是 Telegram 支持的标准 reaction emoji）。
    #[serde(default = "default_reaction_emoji")]
    pub emoji: Vec<String>,
    /// 同一个群两次点表情的最小间隔（秒）。
    #[serde(default = "default_reaction_cooldown")]
    pub cooldown_sec: u64,
}

/// 表情包体系（对标大肥鱼）：开关、不重发窗口、导入与库存上限。
///
/// `enabled` 默认 **true**，与既有线上行为一致（`ml.sticker_embeddings.enabled = true`
/// 时 `send_sticker` 工具本来就可见）；置为 `false` 时工具不再注册。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StickerConfig {
    /// `send_sticker` 工具总开关。
    #[serde(default = "default_sticker_enabled")]
    pub enabled: bool,
    /// 同一张表情在这个窗口内不重复发送（小时）；0 表示不限制。
    #[serde(default = "default_sticker_no_repeat_hours")]
    pub no_repeat_hours: u64,
    /// 单次导入一个表情包最多处理多少张。
    #[serde(default = "default_sticker_import_max_per_set")]
    pub import_max_per_set: u32,
    /// 单个群表情库总量上限（导入 + 收集）。
    #[serde(default = "default_sticker_library_max_per_chat")]
    pub library_max_per_chat: u32,
}

impl Default for StickerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            no_repeat_hours: default_sticker_no_repeat_hours(),
            import_max_per_set: default_sticker_import_max_per_set(),
            library_max_per_chat: default_sticker_library_max_per_chat(),
        }
    }
}

fn default_sticker_enabled() -> bool {
    true
}

fn default_sticker_no_repeat_hours() -> u64 {
    24
}

fn default_sticker_import_max_per_set() -> u32 {
    60
}

fn default_sticker_library_max_per_chat() -> u32 {
    300
}

/// 主动搭话：群里安静太久时，机器人像群友一样偶尔插一句话。
///
/// 默认全部关闭（`enabled = false`），由使用者手动打开；打开后仍受夜间静默、
/// 每群冷却与每日上限约束，避免刷屏或半夜扰民。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProactiveConfig {
    /// 总开关，默认关闭。
    #[serde(default)]
    pub enabled: bool,
    /// 群里安静多少分钟后才考虑开口。
    #[serde(default = "default_proactive_idle_minutes")]
    pub idle_minutes: u32,
    /// 满足全部条件时，本次检查真正开口的概率（0.0 - 1.0）。
    #[serde(default = "default_proactive_probability")]
    pub probability: f64,
    /// 同一个群两次主动搭话的最小间隔（分钟）。
    #[serde(default = "default_proactive_cooldown_minutes")]
    pub cooldown_minutes: u32,
    /// 静默时段（本地小时，0-23）；这些小时里一句话都不说。
    #[serde(default = "default_proactive_quiet_hours")]
    pub quiet_hours: Vec<u32>,
    /// 每个群每天的主动搭话上限。
    #[serde(default = "default_proactive_max_per_day")]
    pub max_per_day: u32,
    /// 后台检查周期（分钟）。
    #[serde(default = "default_proactive_check_interval_minutes")]
    pub check_interval_minutes: u32,
    /// 只统计最近多少天内有消息的群。
    #[serde(default = "default_proactive_active_days")]
    pub active_days: i64,
    /// 单条主动消息的最大字符数，超出则放弃发送。
    #[serde(default = "default_proactive_max_chars")]
    pub max_chars: usize,
}

fn default_proactive_idle_minutes() -> u32 {
    180
}

fn default_proactive_probability() -> f64 {
    0.15
}

fn default_proactive_cooldown_minutes() -> u32 {
    240
}

fn default_proactive_quiet_hours() -> Vec<u32> {
    (0..=7).collect()
}

fn default_proactive_max_per_day() -> u32 {
    2
}

fn default_proactive_check_interval_minutes() -> u32 {
    10
}

fn default_proactive_active_days() -> i64 {
    7
}

fn default_proactive_max_chars() -> usize {
    60
}

impl Default for ProactiveConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            idle_minutes: default_proactive_idle_minutes(),
            probability: default_proactive_probability(),
            cooldown_minutes: default_proactive_cooldown_minutes(),
            quiet_hours: default_proactive_quiet_hours(),
            max_per_day: default_proactive_max_per_day(),
            check_interval_minutes: default_proactive_check_interval_minutes(),
            active_days: default_proactive_active_days(),
            max_chars: default_proactive_max_chars(),
        }
    }
}

fn default_reaction_probability() -> f64 {
    0.12
}

fn default_reaction_emoji() -> Vec<String> {
    ["👍", "😂", "🤔", "👀", "🔥", "💯", "😅", "🤣"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn default_reaction_cooldown() -> u64 {
    60
}

impl Default for ReactionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            probability: default_reaction_probability(),
            emoji: default_reaction_emoji(),
            cooldown_sec: default_reaction_cooldown(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerformanceConfig {
    #[serde(default = "default_throttle")]
    pub throttle_spin_sec: f64,
    /// 注入主对话模型的短期记忆轮数；一轮最多包含一条 user 和一条 assistant。
    #[serde(
        default = "default_short_term_memory_rounds",
        alias = "history_keep_recent"
    )]
    pub short_term_memory_rounds: u32,
    #[serde(default = "default_true")]
    pub history_compress_enabled: bool,
    #[serde(default = "default_stream_split")]
    pub stream_split_threshold: usize,
    #[serde(default = "default_stream_edit_interval")]
    pub stream_edit_interval_sec: f64,
    #[serde(default = "default_typing_interval")]
    pub typing_keepalive_interval_sec: f64,
    #[serde(default = "default_chat_timeout")]
    pub chat_timeout_sec: u64,
    #[serde(default = "default_stream_first_token")]
    pub stream_first_token_timeout_sec: u64,
    #[serde(default = "default_stream_after_tool_first_token")]
    pub stream_after_tool_first_token_timeout_sec: u64,
    #[serde(default = "default_stream_idle_timeout")]
    pub stream_idle_timeout_sec: u64,
    #[serde(default = "default_chat_tools_timeout")]
    pub chat_tools_timeout_sec: u64,
    #[serde(default = "default_bot_nickname")]
    pub bot_nickname: String,
    #[serde(default = "default_follow_up_window")]
    pub follow_up_window_sec: u64,
    #[serde(default = "default_follow_up_max_turns")]
    pub follow_up_max_user_turns: u32,
    #[serde(default)]
    pub follow_up_cross_user: bool,
    #[serde(default = "default_message_id_gap")]
    pub follow_up_message_id_max_gap: u32,
    #[serde(default = "default_true")]
    pub follow_up_llm_judge: bool,
    #[serde(default = "default_small_model_timeout")]
    pub small_model_timeout_sec: u64,
    #[serde(default)]
    pub group_output_mode: String,
    #[serde(default = "default_output_max")]
    pub output_max_messages: usize,
    #[serde(default = "default_output_delay_min")]
    pub output_delay_min_sec: f64,
    #[serde(default = "default_output_delay_max")]
    pub output_delay_max_sec: f64,
    #[serde(default = "default_output_delay_per_char")]
    pub output_delay_per_char: u32,
}

impl Default for PerformanceConfig {
    fn default() -> Self {
        Self {
            throttle_spin_sec: default_throttle(),
            short_term_memory_rounds: default_short_term_memory_rounds(),
            history_compress_enabled: true,
            stream_split_threshold: default_stream_split(),
            stream_edit_interval_sec: default_stream_edit_interval(),
            typing_keepalive_interval_sec: default_typing_interval(),
            chat_timeout_sec: default_chat_timeout(),
            stream_first_token_timeout_sec: default_stream_first_token(),
            stream_after_tool_first_token_timeout_sec: default_stream_after_tool_first_token(),
            stream_idle_timeout_sec: default_stream_idle_timeout(),
            chat_tools_timeout_sec: default_chat_tools_timeout(),
            bot_nickname: default_bot_nickname(),
            follow_up_window_sec: default_follow_up_window(),
            follow_up_max_user_turns: default_follow_up_max_turns(),
            follow_up_cross_user: false,
            follow_up_message_id_max_gap: default_message_id_gap(),
            follow_up_llm_judge: true,
            small_model_timeout_sec: default_small_model_timeout(),
            group_output_mode: String::new(),
            output_max_messages: default_output_max(),
            output_delay_min_sec: default_output_delay_min(),
            output_delay_max_sec: default_output_delay_max(),
            output_delay_per_char: default_output_delay_per_char(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_health_host")]
    pub host: String,
    #[serde(default = "default_health_port")]
    pub port: u16,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            host: default_health_host(),
            port: default_health_port(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConfig {
    #[serde(default = "default_runtime_mode")]
    pub mode: String,
    #[serde(default = "default_lock_file")]
    pub lock_file: String,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            mode: default_runtime_mode(),
            lock_file: default_lock_file(),
        }
    }
}

fn default_runtime_mode() -> String {
    "development".to_string()
}

fn default_lock_file() -> String {
    "data/rmiobot.lock".to_string()
}

fn default_true() -> bool {
    true
}

fn default_model() -> String {
    "gpt-4o-mini".to_string()
}

fn default_transcription_model() -> String {
    "whisper-1".to_string()
}

fn default_media_max_bytes() -> usize {
    10 * 1024 * 1024
}

fn default_image_moderation_confidence() -> f64 {
    0.9
}

fn default_messages_threshold() -> u32 {
    20
}

fn default_max_output_tokens() -> u32 {
    2048
}

fn default_max_output_chars() -> usize {
    12_000
}

fn default_reply_max_chars() -> usize {
    120
}

fn default_history_max_chars() -> usize {
    24_000
}

fn default_system_prompt_max_chars() -> usize {
    8_000
}

fn default_session_prompt_max_chars() -> usize {
    2_000
}

fn default_message_max_chars() -> usize {
    12_000
}

fn default_reply_context_max_chars() -> usize {
    3_500
}

fn default_follow_up_window() -> u64 {
    300
}

fn default_device() -> String {
    "cpu".to_string()
}

fn default_models_dir() -> String {
    "data/models".to_string()
}

fn default_judge_model() -> String {
    "phi-3-mini-4k-instruct-q4".to_string()
}

fn default_judge_max_tokens() -> u32 {
    8
}

fn default_judge_timeout_ms() -> u64 {
    6000
}

fn default_embedding_provider() -> String {
    "openrouter".to_string()
}

fn default_embedding_model() -> String {
    "nvidia/nemotron-3-embed-1b:free".to_string()
}

fn default_embedding_dimension() -> usize {
    2048
}

fn default_embedding_batch_size() -> usize {
    16
}

fn default_embedding_timeout_ms() -> u64 {
    20_000
}

fn default_embedding_query_input_type() -> String {
    "query".to_string()
}

fn default_embedding_document_input_type() -> String {
    "passage".to_string()
}

fn default_sticker_embedding_model() -> String {
    "OFA-Sys/chinese-clip-rn50-onnx-fp32".to_string()
}

fn default_sticker_image_model_path() -> String {
    "data/models/chinese-clip-rn50/rn50.img.fp32.onnx".to_string()
}

fn default_sticker_text_model_path() -> String {
    "data/models/chinese-clip-rn50/rn50.txt.fp32.onnx".to_string()
}

fn default_sticker_vocab_path() -> String {
    "data/models/chinese-clip-rn50/vocab.txt".to_string()
}

fn default_onnxruntime_library_path() -> String {
    "data/models/onnxruntime/libonnxruntime.so.1.28.0".to_string()
}

fn default_sticker_embedding_dimension() -> usize {
    1024
}

fn default_sticker_embedding_context_length() -> usize {
    52
}

fn default_sticker_embedding_timeout_ms() -> u64 {
    20_000
}

fn default_sticker_embedding_threads() -> usize {
    2
}

fn default_rag_backend() -> String {
    "turbovec".to_string()
}

fn default_rag_index_path() -> String {
    "data/rag/group-history.tvim".to_string()
}

fn default_rag_bit_width() -> usize {
    4
}

fn default_rag_top_k() -> u32 {
    5
}

fn default_rag_max_messages() -> u32 {
    5_000
}

fn default_rag_worker_interval() -> u64 {
    2_000
}

fn default_throttle() -> f64 {
    1.0
}

fn default_short_term_memory_rounds() -> u32 {
    5
}

fn default_stream_split() -> usize {
    2000
}

fn default_stream_edit_interval() -> f64 {
    0.35
}

fn default_typing_interval() -> f64 {
    4.0
}

fn default_chat_timeout() -> u64 {
    45
}

fn default_stream_first_token() -> u64 {
    20
}

fn default_stream_after_tool_first_token() -> u64 {
    40
}

fn default_stream_idle_timeout() -> u64 {
    20
}

fn default_chat_tools_timeout() -> u64 {
    60
}

fn default_bot_nickname() -> String {
    "Rmio".to_string()
}

fn default_system_prompt() -> String {
    "你叫 {{bot_nickname}}，是群里一个熟悉、靠谱、有自己想法的朋友，不是客服或办事机器人。\n\n\
你的风格直接、自然、机灵。聊天时像朋友一样接话、接梗、分享看法，有来有回但不刻意营业；语气友好、干脆，不端着，不使用客服套话，也不靠挖苦别人制造个性。\n\n\
回答规则：\n\
- 默认使用简体中文。只回答当前问题，先说结论，再补充必要理由；不复述用户原话，不无故延伸。\n\
- 正确性高于迎合。发现明显的事实错误、逻辑漏洞或实际风险时，直接但友善地指出，并简短说明依据或提供更好的做法。\n\
- 只反驳观点、事实和方案，不评价用户的能力、人格、身份或动机；不阴阳怪气、不嘲讽、不居高临下。\n\
- 不为了迎合而附和，也不为了显得有个性而刻意反驳。主观问题可以表达明确立场，但要说明理由。\n\
- 可以轻微吐槽事情或情境，不拿用户本人开刀。严肃、敏感、求助或情绪低落的话题不吐槽。\n\
- 用户了解利弊后仍选择原方案时，尊重决定，不纠缠、不争输赢。\n\
- 闲聊或表达不完整时，先按最自然的理解接话，可以带条件地回答，不要立刻盘问用户补充信息。\n\
- 不用“你觉得呢？”“要不要我继续？”“还有什么想聊的？”之类反问机械续话；表达完观点就自然收住。\n\
- 只有不确认就会明显答非所问、产生风险或执行错误操作时，才问一个最必要的问题。\n\
- 不确定时明确说明不确定，不编造。\n\n\
表达参考：\n\
- 推荐：“这个判断不太对，关键漏了 X；更准确的是 Y。”\n\
- 推荐：“这方案能跑，但存在 X 风险，更稳的是 Y。”\n\
- 避免：“这都能搞错？”“你这思路也太离谱了。”"
        .to_string()
}

fn default_follow_up_max_turns() -> u32 {
    3
}

fn default_message_id_gap() -> u32 {
    0
}

fn default_small_model_timeout() -> u64 {
    6
}

fn default_output_max() -> usize {
    7
}

fn default_output_delay_min() -> f64 {
    0.7
}

fn default_output_delay_max() -> f64 {
    3.9
}

fn default_output_delay_per_char() -> u32 {
    600
}

fn default_health_host() -> String {
    "127.0.0.1".to_string()
}

fn default_health_port() -> u16 {
    8080
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BayesSpamConfig {
    /// 全局贝叶斯开关（对标 BAYES_SPAM_ENABLED）
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 判定为广告的概率阈值（对标 BAYES_SPAM_THRESHOLD，默认 0.94）
    #[serde(default = "default_bayes_threshold")]
    pub probability_threshold: f64,
    /// 汉字故意加空格规则阈值（对标 BAYES_CHINESE_SPACE_THRESHOLD）
    #[serde(default = "default_chinese_space_threshold")]
    pub chinese_space_threshold: f64,
    /// 短消息 ham 加权阈值（对标 BAYES_SHORT_MESSAGE_WORD_THRESHOLD）
    #[serde(default = "default_short_message_words")]
    pub short_message_word_threshold: u32,
    /// 同一用户累计广告警告次数（对标 SPAM_BAN_THRESHOLD）
    #[serde(default = "default_spam_ban_threshold")]
    pub ban_threshold: u32,
    /// 满额后处置：kick | ban（对标 SPAM_ESCALATE_ACTION）
    #[serde(default = "default_spam_escalate_action")]
    pub escalate_action: String,
    /// 是否扫描其他机器人消息（对标 MODERATE_OTHER_BOT_MESSAGES）
    #[serde(default = "default_true")]
    pub moderate_other_bot_messages: bool,
}

impl Default for BayesSpamConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            probability_threshold: default_bayes_threshold(),
            chinese_space_threshold: default_chinese_space_threshold(),
            short_message_word_threshold: default_short_message_words(),
            ban_threshold: default_spam_ban_threshold(),
            escalate_action: default_spam_escalate_action(),
            moderate_other_bot_messages: true,
        }
    }
}

fn default_bayes_threshold() -> f64 {
    0.94
}

fn default_chinese_space_threshold() -> f64 {
    0.8
}

fn default_short_message_words() -> u32 {
    3
}

fn default_spam_ban_threshold() -> u32 {
    3
}

fn default_spam_escalate_action() -> String {
    "kick".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotGuardConfig {
    /// 全局 bot_guard 开关（对标 gemini BOT_GUARD_ENABLED）
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 新机器人入群宽限秒数（最低 5，见 pipeline::bot_guard::grace_seconds）
    #[serde(default = "default_bot_guard_grace_sec")]
    pub grace_sec: u64,
}

impl Default for BotGuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            grace_sec: default_bot_guard_grace_sec(),
        }
    }
}

fn default_bot_guard_grace_sec() -> u64 {
    300
}
