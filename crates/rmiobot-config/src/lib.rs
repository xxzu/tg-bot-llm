#![deny(unused_must_use)]

mod model;

pub use model::{
    AgentConfig, AgentModelConfig, AgentProviderConfig, AgentToolsConfig, AppConfig,
    BayesSpamConfig, BotGuardConfig, HealthConfig, MlConfig, MlEmbeddingsConfig,
    MlFollowUpJudgeConfig, MlStickerEmbeddingsConfig, PerformanceConfig, PersonalMemoryConfig,
    ProactiveConfig, ProviderRoutingConfig, RagConfig, ReactionConfig, RuntimeConfig,
    StickerConfig, TelegramConfig,
};

use figment::{
    providers::{Env, Format, Toml},
    Figment,
};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("配置加载失败: {0}")]
    Load(#[from] Box<figment::Error>),
    #[error("TOML 解析失败: {0}")]
    Toml(String),
    #[error("未找到配置文件")]
    NotFound,
}

impl AppConfig {
    pub fn telegram_token(&self) -> Result<&str, String> {
        if self.telegram.token.trim().is_empty() {
            Err("Telegram Bot Token 未设置（telegram.token 或 RMIOBOT__TELEGRAM__TOKEN）".into())
        } else {
            Ok(self.telegram.token.trim())
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !matches!(
            self.runtime.mode.as_str(),
            "development" | "gray" | "production"
        ) {
            return Err("runtime.mode 仅支持 development、gray 或 production".into());
        }
        self.telegram_token()?;
        if self.agent.enabled {
            if self.agent.max_output_tokens == 0 {
                return Err("agent.max_output_tokens 必须大于 0".into());
            }
            if self.agent.max_output_chars == 0 {
                return Err("agent.max_output_chars 必须大于 0".into());
            }
            if self.agent.reply_max_chars == 0 {
                return Err("agent.reply_max_chars 必须大于 0".into());
            }
            if self.agent.history_max_chars == 0 {
                return Err("agent.history_max_chars 必须大于 0".into());
            }
            if self.agent.system_prompt_max_chars == 0
                || self.agent.session_prompt_max_chars == 0
                || self.agent.message_max_chars == 0
                || self.agent.reply_context_max_chars == 0
            {
                return Err("agent 的 prompt 输入字符预算必须大于 0".into());
            }
            if self.agent.tools.sticker_min_ready_count == 0 {
                return Err("agent.tools.sticker_min_ready_count 必须大于 0".into());
            }
            let backend_configured = provider_is_configured(&self.agent.backend);
            let has_provider =
                backend_configured || self.agent.providers.iter().any(provider_is_configured);
            if !has_provider {
                return Err(
                    "agent.enabled=true 但未配置有效的 agent.backend/agent.providers (url + api_key)"
                        .into(),
                );
            }
            let mut provider_names = std::collections::HashSet::new();
            if backend_configured {
                let name = self.agent.backend.name.trim();
                if name.is_empty() {
                    return Err("agent.backend.name 不能为空".into());
                }
                provider_names.insert(name);
            }
            for provider in &self.agent.providers {
                let name = provider.name.trim();
                if name.is_empty() {
                    return Err("agent.providers 中的 provider.name 不能为空".into());
                }
                if !provider_is_configured(provider) {
                    return Err(format!("Provider {name} 缺少有效的 url/api_key 配置"));
                }
                if !provider_names.insert(name) {
                    return Err(format!("Provider 名称重复: {name}"));
                }
            }
            let mut model_ids = std::collections::HashSet::new();
            for model in &self.agent.models {
                let id = model.id.trim();
                if id.is_empty() {
                    return Err("agent.models 不能包含空模型 ID".into());
                }
                if !model_ids.insert(id) {
                    return Err(format!("agent.models 逻辑模型 ID 重复: {id}"));
                }
                let provider = if model.provider.trim().is_empty() {
                    self.agent.backend.name.trim()
                } else {
                    model.provider.trim()
                };
                if provider.is_empty() {
                    return Err(format!(
                        "模型 {id} 未指定 provider，且 agent.backend.name 为空"
                    ));
                }
                if !provider_names.contains(provider) {
                    return Err(format!("模型 {id} 引用了不存在的 Provider: {provider}"));
                }
            }
            if !self.agent.models.is_empty()
                && !self
                    .agent
                    .models
                    .iter()
                    .any(|model| model.id == self.agent.default_model)
            {
                return Err("agent.default_model 必须存在于 agent.models 列表中".into());
            }
            if !self.agent.models.is_empty()
                && self
                    .agent
                    .fallback_models
                    .iter()
                    .any(|fallback| !self.agent.models.iter().any(|model| model.id == *fallback))
            {
                return Err("agent.fallback_models 中的模型必须存在于 agent.models 列表中".into());
            }
            if !self.agent.vision_model.trim().is_empty()
                && !self
                    .agent
                    .models
                    .iter()
                    .any(|model| model.id == self.agent.vision_model && model.vision)
            {
                return Err(
                    "agent.vision_model 必须引用 agent.models 中 vision=true 的模型".into(),
                );
            }
            if self
                .agent
                .fallback_models
                .iter()
                .any(|model| model.trim().is_empty())
            {
                return Err("agent.fallback_models 不能包含空模型 ID".into());
            }
            let routing = &self.agent.provider_routing;
            if routing.max_provider_attempts == 0 {
                return Err("agent.provider_routing.max_provider_attempts 必须大于 0".into());
            }
            if routing.timeout_failure_threshold == 0 || routing.server_error_failure_threshold == 0
            {
                return Err("Provider 失败阈值必须大于 0".into());
            }
            if routing.max_cooldown_sec == 0
                || routing.cooldown_429_sec > routing.max_cooldown_sec
                || routing.cooldown_timeout_sec > routing.max_cooldown_sec
                || routing.cooldown_5xx_sec > routing.max_cooldown_sec
                || routing.half_open_after_sec > routing.max_cooldown_sec
            {
                return Err("Provider 冷却配置无效".into());
            }
        }
        if self.proactive.enabled {
            let proactive = &self.proactive;
            if !(0.0..=1.0).contains(&proactive.probability) {
                return Err("proactive.probability 必须在 0.0 - 1.0 之间".into());
            }
            if proactive.idle_minutes == 0 {
                return Err("proactive.idle_minutes 必须大于 0".into());
            }
            if proactive.cooldown_minutes == 0 {
                return Err("proactive.cooldown_minutes 必须大于 0".into());
            }
            if proactive.max_per_day == 0 {
                return Err("proactive.max_per_day 必须大于 0".into());
            }
            if proactive.check_interval_minutes == 0 {
                return Err("proactive.check_interval_minutes 必须大于 0".into());
            }
            if proactive.max_chars == 0 {
                return Err("proactive.max_chars 必须大于 0".into());
            }
            if proactive.quiet_hours.iter().any(|hour| *hour > 23) {
                return Err("proactive.quiet_hours 只能是 0-23 的小时".into());
            }
        }
        if matches!(self.runtime.mode.as_str(), "gray" | "production") {
            if !self.health.enabled {
                return Err("production 模式必须启用 health 服务".into());
            }
            if self.runtime.lock_file.trim().is_empty() {
                return Err("production 模式必须设置 runtime.lock_file".into());
            }
            if self.database_url.contains("mode=memory")
                || self.bayes_database_url.contains("mode=memory")
            {
                return Err("production 模式禁止使用内存数据库".into());
            }
            if self.agent.tools.enabled
                && self.agent.tools.websearch_enabled
                && (self.agent.tools.websearch_url.trim().is_empty()
                    || (self.agent.tools.websearch_api_key.trim().is_empty()
                        && !is_local_websearch_url(&self.agent.tools.websearch_url)))
            {
                return Err("production 开启 websearch 时必须配置 URL 和 API Key".into());
            }
            if self.agent.tools.enabled
                && self.agent.tools.firecrawl_enabled
                && (self.agent.tools.firecrawl_url.trim().is_empty()
                    || (!self.agent.tools.firecrawl_url.starts_with("https://")
                        && !is_local_websearch_url(&self.agent.tools.firecrawl_url)))
            {
                return Err("Firecrawl URL 必须使用 HTTPS 或本机地址".into());
            }
            if self.agent.tools.enabled
                && self.agent.tools.weather_enabled
                && [
                    &self.agent.tools.weather_geocoding_url,
                    &self.agent.tools.weather_forecast_url,
                ]
                .iter()
                .any(|url| !url.starts_with("https://") && !is_local_websearch_url(url))
            {
                return Err("天气服务 URL 必须使用 HTTPS 或本机地址".into());
            }
            let resolver = &self.agent.tools;
            if (resolver.member_resolver_api_id == 0)
                != resolver.member_resolver_api_hash.trim().is_empty()
            {
                return Err("MTProto 成员解析必须同时配置 api_id 和 api_hash".into());
            }
        }
        if self.rag.enabled {
            if !self.ml.embeddings.enabled {
                return Err("rag.enabled=true 时必须启用 ml.embeddings.enabled".into());
            }
            if !matches!(self.rag.backend.as_str(), "sqlite_vec" | "turbovec") {
                return Err("rag.backend 仅支持 sqlite_vec 或 turbovec".into());
            }
            if self.ml.embeddings.dimension == 0 || !self.ml.embeddings.dimension.is_multiple_of(8)
            {
                return Err("ml.embeddings.dimension 必须是正的 8 的倍数".into());
            }
            if self.ml.embeddings.batch_size == 0 {
                return Err("ml.embeddings.batch_size 必须大于 0".into());
            }
            if self.rag.top_k == 0 || self.rag.max_messages_per_chat == 0 {
                return Err("rag.top_k 和 max_messages_per_chat 必须大于 0".into());
            }
            if !matches!(self.rag.turbovec_bit_width, 2..=4) {
                return Err("rag.turbovec_bit_width 仅支持 2、3、4".into());
            }
            if self.rag.backend == "turbovec" && self.rag.turbovec_index_path.trim().is_empty() {
                return Err("TurboVec 后端必须配置 turbovec_index_path".into());
            }
            let provider_name = self.ml.embeddings.provider.trim();
            let provider_exists = (self.agent.backend.name.trim() == provider_name
                && provider_is_configured(&self.agent.backend))
                || self.agent.providers.iter().any(|provider| {
                    provider.name.trim() == provider_name && provider_is_configured(provider)
                });
            if !provider_exists {
                return Err(format!(
                    "ml.embeddings.provider 引用了未配置的 Provider: {provider_name}"
                ));
            }
        }
        if self.ml.sticker_embeddings.enabled {
            let sticker = &self.ml.sticker_embeddings;
            if sticker.model_id.trim().is_empty() {
                return Err("ml.sticker_embeddings.model_id 不能为空".into());
            }
            if sticker.dimension == 0 || !sticker.dimension.is_multiple_of(8) {
                return Err("ml.sticker_embeddings.dimension 必须是正的 8 的倍数".into());
            }
            if sticker.context_length < 3 {
                return Err("ml.sticker_embeddings.context_length 必须至少为 3".into());
            }
            if sticker.timeout_ms == 0 || sticker.intra_threads == 0 {
                return Err("ml.sticker_embeddings 的 timeout_ms/intra_threads 必须大于 0".into());
            }
            if [
                &sticker.image_model_path,
                &sticker.text_model_path,
                &sticker.vocab_path,
                &sticker.runtime_library_path,
            ]
            .iter()
            .any(|path| path.trim().is_empty())
            {
                return Err("ml.sticker_embeddings 的模型与词表路径不能为空".into());
            }
        }
        if self.personal_memory.enabled {
            let memory = &self.personal_memory;
            if memory.review_interval_turns == 0
                || memory.global_prompt_max_chars == 0
                || memory.chat_prompt_max_chars == 0
                || memory.max_entries_per_scope == 0
                || memory.extraction_timeout_sec == 0
            {
                return Err("personal_memory 的轮次、容量与超时配置必须大于 0".into());
            }
            if !(0.5..=1.0).contains(&memory.min_confidence) {
                return Err("personal_memory.min_confidence 必须位于 0.5..=1.0".into());
            }
        }
        if self.sticker.import_max_per_set == 0 {
            return Err("sticker.import_max_per_set 必须大于 0".into());
        }
        if self.sticker.import_max_per_set > 200 {
            return Err("sticker.import_max_per_set 不能超过 200".into());
        }
        if self.sticker.library_max_per_chat < self.sticker.import_max_per_set {
            return Err("sticker.library_max_per_chat 不能小于 import_max_per_set".into());
        }
        if self.sticker.library_max_per_chat > 5000 {
            return Err("sticker.library_max_per_chat 不能超过 5000".into());
        }
        if self.sticker.no_repeat_hours > 24 * 30 {
            return Err("sticker.no_repeat_hours 不能超过 720".into());
        }
        Ok(())
    }

    pub fn load() -> Result<Self, ConfigError> {
        Self::load_from_paths(&[
            Path::new("config/settings.toml"),
            Path::new("config/local.toml"),
        ])
    }

    pub fn load_example() -> Result<Self, ConfigError> {
        Self::load_from_paths(&[Path::new("config/settings.example.toml")])
    }

    pub fn load_from_paths(paths: &[&Path]) -> Result<Self, ConfigError> {
        let mut figment = Figment::new();
        let mut backend = AgentProviderConfig::default();

        for path in paths {
            let resolved = resolve_path(path);
            if resolved.exists() {
                let source = std::fs::read_to_string(&resolved)
                    .map_err(|e| ConfigError::Toml(format!("{}: {e}", resolved.display())))?;
                let value: toml::Value = toml::from_str(&source)
                    .map_err(|e| ConfigError::Toml(format!("{}: {e}", resolved.display())))?;
                if let Some(agent) = value.get("agent") {
                    for (key, target) in [
                        ("name", &mut backend.name),
                        ("url", &mut backend.url),
                        ("api_key", &mut backend.api_key),
                        ("api_type", &mut backend.api_type),
                    ] {
                        if let Some(value) = agent
                            .get("backend")
                            .and_then(|backend| backend.get(key))
                            .and_then(toml::Value::as_str)
                        {
                            *target = value.to_string();
                        }
                    }
                    if let Some(priority) = agent
                        .get("backend")
                        .and_then(|backend| backend.get("priority"))
                        .and_then(toml::Value::as_integer)
                    {
                        backend.priority = u32::try_from(priority).map_err(|_| {
                            ConfigError::Toml(
                                "agent.backend.priority 必须是非负的 32 位整数".into(),
                            )
                        })?;
                    }
                }
                figment = figment.merge(Toml::file(resolved));
            }
        }

        if backend.api_type.is_empty() {
            backend.api_type = "chat_completions".into();
        }
        figment = figment.merge(Env::prefixed("RMIOBOT__").split("__"));

        let mut config: AppConfig = figment
            .extract()
            .map_err(|e| ConfigError::Load(Box::new(e)))?;
        // 空 Env provider 会让 Figment 丢弃带 default 的嵌套 backend；先从 TOML
        // 显式提取，再逐项应用环境变量，避免静默回退为空配置。
        for (key, target) in [
            ("RMIOBOT__AGENT__BACKEND__NAME", &mut backend.name),
            ("RMIOBOT__AGENT__BACKEND__URL", &mut backend.url),
            ("RMIOBOT__AGENT__BACKEND__API_KEY", &mut backend.api_key),
            ("RMIOBOT__AGENT__BACKEND__API_TYPE", &mut backend.api_type),
        ] {
            if let Ok(value) = std::env::var(key) {
                *target = value;
            }
        }
        if let Ok(value) = std::env::var("RMIOBOT__AGENT__BACKEND__PRIORITY") {
            backend.priority = value.parse().map_err(|_| {
                ConfigError::Toml("RMIOBOT__AGENT__BACKEND__PRIORITY 必须是非负的 32 位整数".into())
            })?;
        }
        config.telegram.token = resolve_secret_reference(&config.telegram.token)?;
        backend.api_key = resolve_secret_reference(&backend.api_key)?;
        for provider in &mut config.agent.providers {
            provider.api_key = resolve_secret_reference(&provider.api_key)?;
        }
        config.agent.tools.websearch_api_key =
            resolve_secret_reference(&config.agent.tools.websearch_api_key)?;
        config.agent.tools.firecrawl_api_key =
            resolve_secret_reference(&config.agent.tools.firecrawl_api_key)?;
        config.agent.tools.member_resolver_api_hash =
            resolve_secret_reference(&config.agent.tools.member_resolver_api_hash)?;
        if config.owners.is_empty() {
            if let Ok(owner) = std::env::var("OWNER_ID") {
                if let Ok(owner_id) = owner.trim().parse() {
                    config.owners.push(owner_id);
                }
            }
        }
        config.agent.backend = backend;
        Ok(config)
    }
}

fn is_local_websearch_url(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:")
}

fn provider_is_configured(provider: &AgentProviderConfig) -> bool {
    !provider.url.trim().is_empty()
        && !provider.api_key.trim().is_empty()
        && provider.api_key.trim() != "REPLACE_ME"
}

fn resolve_secret_reference(value: &str) -> Result<String, ConfigError> {
    let Some(variable) = value.trim().strip_prefix("env:") else {
        return Ok(value.to_string());
    };
    std::env::var(variable)
        .map_err(|_| ConfigError::Toml(format!("环境变量引用未设置: {variable}")))
}

fn resolve_path(path: &Path) -> PathBuf {
    if path.is_absolute() || path.exists() {
        return path.to_path_buf();
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_example_config() {
        let cfg = AppConfig::load_example().expect("example config");
        assert_eq!(cfg.performance.bot_nickname, "Rmio");
        assert_eq!(cfg.performance.follow_up_window_sec, 300);
        assert_eq!(cfg.performance.output_max_messages, 7);
        assert!(cfg.agent.system_prompt.contains("像朋友一样接话、接梗"));
        assert!(cfg.agent.system_prompt.contains("不要我继续"));
        assert!(cfg.agent.system_prompt.contains("执行错误操作"));
        assert!(cfg.bayes_spam.enabled);
        assert!((cfg.bayes_spam.probability_threshold - 0.94).abs() < f64::EPSILON);
        assert!(cfg.bot_guard.enabled);
        assert_eq!(cfg.bot_guard.grace_sec, 300);
        assert!((cfg.performance.stream_edit_interval_sec - 0.5).abs() < f64::EPSILON);
        assert_eq!(cfg.agent.backend.name, "openai");
        assert_eq!(
            cfg.ml.embeddings.model_id,
            "nvidia/nemotron-3-embed-1b:free"
        );
        assert_eq!(cfg.ml.embeddings.dimension, 2048);
        assert!(!cfg.ml.embeddings.enabled);
        assert_eq!(cfg.ml.sticker_embeddings.dimension, 1024);
        assert!(!cfg.ml.sticker_embeddings.enabled);
        assert!(!cfg.rag.enabled);
        assert!(cfg.personal_memory.enabled);
        assert_eq!(cfg.personal_memory.review_interval_turns, 5);
    }

    #[test]
    fn proactive_defaults_are_disabled_and_guarded() {
        let cfg = ProactiveConfig::default();
        assert!(!cfg.enabled, "主动搭话必须默认关闭");
        assert_eq!(cfg.idle_minutes, 180);
        assert!((cfg.probability - 0.15).abs() < f64::EPSILON);
        assert_eq!(cfg.cooldown_minutes, 240);
        assert_eq!(cfg.quiet_hours, (0..=7).collect::<Vec<u32>>());
        assert_eq!(cfg.max_per_day, 2);
        assert_eq!(cfg.check_interval_minutes, 10);

        let example = AppConfig::load_example().expect("example config");
        assert!(!example.proactive.enabled);
        assert_eq!(example.proactive.max_per_day, 2);
    }

    #[test]
    fn proactive_rejects_impossible_windows() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend.api_key = "test-key".into();
        cfg.proactive.enabled = true;
        cfg.validate().expect("baseline proactive config");

        cfg.proactive.probability = 1.5;
        assert!(cfg
            .validate()
            .expect_err("probability > 1 must fail")
            .contains("proactive.probability"));

        cfg.proactive.probability = 0.2;
        cfg.proactive.quiet_hours = vec![24];
        assert!(cfg
            .validate()
            .expect_err("hour 24 must fail")
            .contains("quiet_hours"));
    }

    #[test]
    fn default_persona_prefers_natural_chat_over_reflexive_questions() {
        let prompt = AgentConfig::default().system_prompt;
        assert!(prompt.contains("像朋友一样接话、接梗"));
        assert!(prompt.contains("你觉得呢"));
        assert!(prompt.contains("表达完观点就自然收住"));
        assert!(prompt.contains("执行错误操作"));
    }

    #[test]
    fn validate_requires_token_when_enabled_agent_needs_provider() {
        let mut cfg = AppConfig::load_example().expect("example");
        assert!(cfg.validate().is_err());
        cfg.telegram.token = "test-token".into();
        assert!(cfg.validate().is_err());
        cfg.agent.enabled = false;
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn prompt_input_budgets_must_be_positive() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend.api_key = "test-key".into();
        cfg.agent.message_max_chars = 0;

        assert!(cfg
            .validate()
            .expect_err("zero prompt budget must fail")
            .contains("prompt 输入字符预算"));
    }

    #[test]
    fn sticker_semantic_inventory_threshold_must_be_positive() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend.api_key = "test-key".into();
        cfg.agent.tools.sticker_min_ready_count = 0;

        assert!(cfg
            .validate()
            .expect_err("zero sticker threshold must fail")
            .contains("sticker_min_ready_count"));
    }

    #[test]
    fn sticker_limits_and_defaults_are_guarded() {
        let defaults = StickerConfig::default();
        assert!(defaults.enabled, "表情包默认开启，保持既有 send_sticker 行为");
        assert_eq!(defaults.no_repeat_hours, 24);
        assert_eq!(defaults.import_max_per_set, 60);
        assert_eq!(defaults.library_max_per_chat, 300);

        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend.api_key = "test-key".into();
        assert!(!cfg.sticker.enabled, "示例配置保持关闭");
        cfg.validate().expect("example sticker config");

        cfg.sticker.library_max_per_chat = 10;
        assert!(cfg
            .validate()
            .expect_err("library cap below import cap must fail")
            .contains("library_max_per_chat"));

        cfg.sticker.library_max_per_chat = 300;
        cfg.sticker.import_max_per_set = 0;
        assert!(cfg
            .validate()
            .expect_err("zero import cap must fail")
            .contains("import_max_per_set"));

        cfg.sticker.import_max_per_set = 60;
        cfg.sticker.no_repeat_hours = 24 * 31;
        assert!(cfg
            .validate()
            .expect_err("absurd no-repeat window must fail")
            .contains("no_repeat_hours"));
    }

    #[test]
    fn rag_requires_embeddings_and_configured_provider() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.enabled = false;
        cfg.rag.enabled = true;
        assert!(cfg
            .validate()
            .expect_err("RAG without embeddings must fail")
            .contains("ml.embeddings.enabled"));

        cfg.ml.embeddings.enabled = true;
        assert!(cfg
            .validate()
            .expect_err("unknown embedding provider must fail")
            .contains("Provider"));

        cfg.agent.backend.name = "openrouter".into();
        cfg.agent.backend.api_key = "embedding-test-key".into();
        cfg.validate().expect("RAG config");
    }

    #[test]
    fn sticker_embeddings_validate_independently_from_rag() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.enabled = false;
        cfg.ml.sticker_embeddings.enabled = true;
        cfg.ml.sticker_embeddings.dimension = 0;
        assert!(cfg
            .validate()
            .expect_err("zero sticker dimension must fail")
            .contains("sticker_embeddings.dimension"));

        cfg.ml.sticker_embeddings.dimension = 1024;
        cfg.validate()
            .expect("standalone sticker embeddings config");
    }

    #[test]
    fn production_rejects_placeholder_tools() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend = AgentProviderConfig {
            name: "openai".into(),
            url: "https://api.example.com/v1".into(),
            api_key: "test-key".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        };
        cfg.runtime.mode = "production".into();
        cfg.agent.tools.enabled = true;
        assert!(cfg
            .validate()
            .expect_err("websearch config must fail")
            .contains("websearch"));
    }

    #[test]
    fn production_baseline_is_valid() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend = AgentProviderConfig {
            name: "openai".into(),
            url: "https://api.example.com/v1".into(),
            api_key: "test-key".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        };
        cfg.runtime.mode = "production".into();
        cfg.agent.tools.enabled = false;
        cfg.validate().expect("production baseline");
    }

    #[test]
    fn telegram_token_is_independent_from_runtime_mode() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "single-token".into();
        cfg.runtime.mode = "production".into();
        assert_eq!(cfg.telegram_token().expect("token"), "single-token");
    }

    #[test]
    fn legacy_tool_model_is_accepted_but_ignored_by_dispatch() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend = AgentProviderConfig {
            name: "openai".into(),
            url: "https://api.example.com/v1".into(),
            api_key: "test-key".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        };
        cfg.agent.tool_model = "missing-tool-model".into();
        cfg.validate()
            .expect("legacy tool_model remains compatible");
    }

    #[test]
    fn fallback_models_must_be_in_allowed_models() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend = AgentProviderConfig {
            name: "openai".into(),
            url: "https://api.example.com/v1".into(),
            api_key: "test-key".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        };
        cfg.agent.fallback_models = vec!["missing-fallback-model".into()];
        assert!(cfg
            .validate()
            .expect_err("unknown fallback model must fail")
            .contains("fallback_models"));
    }

    #[test]
    fn validates_multi_provider_model_mapping() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend.api_key = "test-key".into();
        cfg.agent.providers = vec![AgentProviderConfig {
            name: "nvidia".into(),
            url: "https://integrate.api.nvidia.com/v1".into(),
            api_key: "nvidia-test-key".into(),
            api_type: "chat_completions".into(),
            priority: 20,
        }];
        cfg.agent.models.push(AgentModelConfig {
            id: "nvidia-fast".into(),
            provider: "nvidia".into(),
            upstream_id: "stepfun-ai/step-3.7-flash".into(),
            label: "NVIDIA Fast".into(),
            vision: false,
        });

        cfg.validate().expect("multi-provider config");
    }

    #[test]
    fn rejects_removed_model_capabilities_field() {
        let error = toml::from_str::<AgentModelConfig>(
            r#"
id = "old-model"
provider = "openai"
capabilities = ["chat", "stream", "tools"]
"#,
        )
        .expect_err("capabilities is intentionally not backwards compatible");
        assert!(error.to_string().contains("capabilities"));
    }

    #[test]
    fn vision_model_must_reference_a_vision_model() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend.api_key = "test-key".into();
        cfg.agent.models[0].vision = false;
        assert!(cfg
            .validate()
            .expect_err("non-vision override must fail")
            .contains("vision=true"));
    }

    #[test]
    fn accepts_explicit_anonymous_provider_marker() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend.api_key = "test-key".into();
        cfg.agent.providers = vec![AgentProviderConfig {
            name: "anonymous".into(),
            url: "https://example.com/v1".into(),
            api_key: "none".into(),
            api_type: "chat_completions".into(),
            priority: 30,
        }];
        cfg.agent.models.push(AgentModelConfig {
            id: "anonymous-model".into(),
            provider: "anonymous".into(),
            upstream_id: "upstream-model".into(),
            label: "Anonymous Model".into(),
            vision: false,
        });
        cfg.validate().expect("anonymous provider config");
    }

    #[test]
    fn rejects_duplicate_provider_names() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend.api_key = "test-key".into();
        cfg.agent.providers = vec![AgentProviderConfig {
            name: "openai".into(),
            url: "https://backup.example.com/v1".into(),
            api_key: "backup-key".into(),
            api_type: "chat_completions".into(),
            priority: 20,
        }];

        assert!(cfg
            .validate()
            .expect_err("duplicate provider must fail")
            .contains("重复"));
    }

    #[test]
    fn rejects_unknown_model_provider_and_duplicate_logical_ids() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.telegram.token = "test-token".into();
        cfg.agent.backend.api_key = "test-key".into();
        cfg.agent.models[0].provider = "missing".into();
        assert!(cfg
            .validate()
            .expect_err("unknown model provider must fail")
            .contains("不存在"));

        cfg.agent.models[0].provider = "openai".into();
        cfg.agent.models.push(cfg.agent.models[0].clone());
        assert!(cfg
            .validate()
            .expect_err("duplicate logical model id must fail")
            .contains("逻辑模型 ID 重复"));
    }

    #[test]
    fn resolves_env_references_for_every_provider_api_key() {
        const TELEGRAM_ENV: &str = "RMIOBOT_TEST_TELEGRAM_TOKEN";
        const FIRST_ENV: &str = "RMIOBOT_TEST_PROVIDER_KEY_FIRST";
        const SECOND_ENV: &str = "RMIOBOT_TEST_PROVIDER_KEY_SECOND";
        const FIRECRAWL_ENV: &str = "RMIOBOT_TEST_FIRECRAWL_KEY";
        std::env::set_var(TELEGRAM_ENV, "telegram-secret");
        std::env::set_var(FIRST_ENV, "first-secret");
        std::env::set_var(SECOND_ENV, "second-secret");
        std::env::set_var(FIRECRAWL_ENV, "firecrawl-secret");

        let path = std::env::temp_dir().join(format!(
            "rmiobot-config-providers-{}.toml",
            std::process::id()
        ));
        std::fs::write(
            &path,
            format!(
                r#"
[telegram]
token = "env:{TELEGRAM_ENV}"

[agent]
enabled = true
default_model = "first-model"

[[agent.providers]]
name = "first"
url = "https://first.example.com/v1"
api_key = "env:{FIRST_ENV}"
priority = 10

[[agent.providers]]
name = "second"
url = "https://second.example.com/v1"
api_key = "env:{SECOND_ENV}"
priority = 20

[[agent.models]]
id = "first-model"
provider = "first"
upstream_id = "upstream-first"

[agent.tools]
firecrawl_enabled = true
firecrawl_api_key = "env:{FIRECRAWL_ENV}"
"#
            ),
        )
        .expect("write temp config");

        let cfg = AppConfig::load_from_paths(&[path.as_path()]).expect("load providers");
        assert_eq!(cfg.telegram.token, "telegram-secret");
        assert_eq!(cfg.agent.providers[0].api_key, "first-secret");
        assert_eq!(cfg.agent.providers[1].api_key, "second-secret");
        assert_eq!(cfg.agent.tools.firecrawl_api_key, "firecrawl-secret");
        cfg.validate().expect("resolved providers validate");

        let _ = std::fs::remove_file(path);
        std::env::remove_var(TELEGRAM_ENV);
        std::env::remove_var(FIRST_ENV);
        std::env::remove_var(SECOND_ENV);
        std::env::remove_var(FIRECRAWL_ENV);
    }
}
