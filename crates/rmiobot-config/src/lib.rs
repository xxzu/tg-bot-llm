#![deny(unused_must_use)]

mod model;

pub use model::{
    AgentConfig, AgentModelConfig, AgentProviderConfig, AgentToolsConfig, AppConfig,
    BayesSpamConfig, BotGuardConfig, HealthConfig, MlConfig, MlEmbeddingsConfig,
    MlFollowUpJudgeConfig, PerformanceConfig, ProviderRoutingConfig, RagConfig, RuntimeConfig,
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
    pub fn effective_token(&self) -> Result<&str, String> {
        if self.runtime.mode == "production" {
            if !self.runtime.use_production_token {
                return Err(
                    "production 模式必须显式设置 use_production_token=true；灰度请使用 mode=gray"
                        .into(),
                );
            }
            if self.runtime.gray_validation_receipt.trim() != "GRAY_VALIDATED" {
                return Err(
                    "正式 Token 已锁定：完成灰度清单后设置 gray_validation_receipt=GRAY_VALIDATED"
                        .into(),
                );
            }
            if self.production_token.trim().is_empty() {
                return Err("production 模式要求 production_token 非空".into());
            }
            Ok(self.production_token.trim())
        } else {
            if self.runtime.use_production_token {
                return Err("正式 Token 只能在 runtime.mode=production 时启用".into());
            }
            if self.token.trim().is_empty() {
                Err("灰度 token 未设置（token 或 RMIOBOT__TOKEN）".into())
            } else {
                Ok(self.token.trim())
            }
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !matches!(
            self.runtime.mode.as_str(),
            "development" | "gray" | "production"
        ) {
            return Err("runtime.mode 仅支持 development、gray 或 production".into());
        }
        self.effective_token()?;
        if self.agent.enabled {
            if self.agent.max_output_tokens == 0 {
                return Err("agent.max_output_tokens 必须大于 0".into());
            }
            if self.agent.max_output_chars == 0 {
                return Err("agent.max_output_chars 必须大于 0".into());
            }
            if self.agent.history_max_chars == 0 {
                return Err("agent.history_max_chars 必须大于 0".into());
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
            if !self.agent.tool_model.trim().is_empty()
                && !self.agent.models.is_empty()
                && !self
                    .agent
                    .models
                    .iter()
                    .any(|model| model.id == self.agent.tool_model)
            {
                return Err("agent.tool_model 必须存在于 agent.models 列表中".into());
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
        let mut secrets_env_file = String::new();

        for path in paths {
            let resolved = resolve_path(path);
            if resolved.exists() {
                let source = std::fs::read_to_string(&resolved)
                    .map_err(|e| ConfigError::Toml(format!("{}: {e}", resolved.display())))?;
                let value: toml::Value = toml::from_str(&source)
                    .map_err(|e| ConfigError::Toml(format!("{}: {e}", resolved.display())))?;
                if let Some(path) = value.get("secrets_env_file").and_then(toml::Value::as_str) {
                    secrets_env_file = path.to_string();
                }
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
        if !secrets_env_file.trim().is_empty() {
            dotenvy::from_path(secrets_env_file.trim()).map_err(|error| {
                ConfigError::Toml(format!("加载 secrets_env_file 失败: {error}"))
            })?;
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
        config.token = resolve_secret_reference(&config.token)?;
        config.production_token = resolve_secret_reference(&config.production_token)?;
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
        assert!(!cfg.rag.enabled);
    }

    #[test]
    fn validate_requires_token_when_enabled_agent_needs_provider() {
        let mut cfg = AppConfig::load_example().expect("example");
        assert!(cfg.validate().is_err());
        cfg.token = "test-token".into();
        assert!(cfg.validate().is_err());
        cfg.agent.enabled = false;
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn rag_requires_embeddings_and_configured_provider() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.token = "test-token".into();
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
    fn production_rejects_placeholder_tools() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.token = "test-token".into();
        cfg.agent.backend = AgentProviderConfig {
            name: "openai".into(),
            url: "https://api.example.com/v1".into(),
            api_key: "test-key".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        };
        cfg.runtime.mode = "production".into();
        cfg.production_token = "production-token".into();
        cfg.runtime.use_production_token = true;
        cfg.runtime.gray_validation_receipt = "GRAY_VALIDATED".into();
        cfg.agent.tools.enabled = true;
        assert!(cfg
            .validate()
            .expect_err("websearch config must fail")
            .contains("websearch"));
    }

    #[test]
    fn production_baseline_is_valid() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.token = "test-token".into();
        cfg.agent.backend = AgentProviderConfig {
            name: "openai".into(),
            url: "https://api.example.com/v1".into(),
            api_key: "test-key".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        };
        cfg.runtime.mode = "production".into();
        cfg.production_token = "production-token".into();
        cfg.runtime.use_production_token = true;
        cfg.runtime.gray_validation_receipt = "GRAY_VALIDATED".into();
        cfg.agent.tools.enabled = false;
        cfg.validate().expect("production baseline");
    }

    #[test]
    fn production_token_requires_gray_receipt() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.token = "gray-token".into();
        cfg.production_token = "production-token".into();
        cfg.runtime.mode = "production".into();
        cfg.runtime.use_production_token = true;
        assert!(cfg.effective_token().is_err());
        cfg.runtime.gray_validation_receipt = "GRAY_VALIDATED".into();
        assert_eq!(cfg.effective_token().expect("unlocked"), "production-token");
    }

    #[test]
    fn tool_model_must_be_in_allowed_models() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.token = "test-token".into();
        cfg.agent.backend = AgentProviderConfig {
            name: "openai".into(),
            url: "https://api.example.com/v1".into(),
            api_key: "test-key".into(),
            api_type: "chat_completions".into(),
            priority: 0,
        };
        cfg.agent.tool_model = "missing-tool-model".into();
        assert!(cfg
            .validate()
            .expect_err("unknown tool model must fail")
            .contains("tool_model"));
    }

    #[test]
    fn fallback_models_must_be_in_allowed_models() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.token = "test-token".into();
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
        cfg.token = "test-token".into();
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
            capabilities: vec!["chat".into(), "tools".into()],
        });

        cfg.validate().expect("multi-provider config");
    }

    #[test]
    fn accepts_explicit_anonymous_provider_marker() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.token = "test-token".into();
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
            capabilities: vec!["chat".into()],
        });
        cfg.validate().expect("anonymous provider config");
    }

    #[test]
    fn rejects_duplicate_provider_names() {
        let mut cfg = AppConfig::load_example().expect("example");
        cfg.token = "test-token".into();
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
        cfg.token = "test-token".into();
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
        const FIRST_ENV: &str = "RMIOBOT_TEST_PROVIDER_KEY_FIRST";
        const SECOND_ENV: &str = "RMIOBOT_TEST_PROVIDER_KEY_SECOND";
        const FIRECRAWL_ENV: &str = "RMIOBOT_TEST_FIRECRAWL_KEY";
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
token = "test-token"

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
        assert_eq!(cfg.agent.providers[0].api_key, "first-secret");
        assert_eq!(cfg.agent.providers[1].api_key, "second-secret");
        assert_eq!(cfg.agent.tools.firecrawl_api_key, "firecrawl-secret");
        cfg.validate().expect("resolved providers validate");

        let _ = std::fs::remove_file(path);
        std::env::remove_var(FIRST_ENV);
        std::env::remove_var(SECOND_ENV);
        std::env::remove_var(FIRECRAWL_ENV);
    }
}
