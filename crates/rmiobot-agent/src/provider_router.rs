use crate::client::LlmError;
use rmiobot_config::{AgentConfig, AgentModelConfig, AgentProviderConfig, ProviderRoutingConfig};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::Mutex;

const LEGACY_PROVIDER_NAME: &str = "default";

/// A resolved logical model and its concrete upstream provider/model pair.
///
/// The provider credential is deliberately private and omitted from `Debug`.
#[derive(Clone)]
pub struct ModelTarget {
    pub logical_id: String,
    pub upstream_id: String,
    pub provider_name: String,
    pub capabilities: Vec<String>,
    provider: Arc<AgentProviderConfig>,
}

impl ModelTarget {
    pub fn supports(&self, capability: &str) -> bool {
        self.capabilities
            .iter()
            .any(|candidate| candidate == capability)
    }

    pub(crate) fn provider(&self) -> &AgentProviderConfig {
        self.provider.as_ref()
    }
}

impl fmt::Debug for ModelTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModelTarget")
            .field("logical_id", &self.logical_id)
            .field("upstream_id", &self.upstream_id)
            .field("provider_name", &self.provider_name)
            .field("capabilities", &self.capabilities)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderFailure {
    RateLimited { retry_after: Option<Duration> },
    Timeout,
    Transport,
    Server { status: u16 },
    Unauthorized,
    ModelOrRequest,
    InvalidResponse,
    StreamInterrupted,
}

impl ProviderFailure {
    pub fn from_llm_error(error: &LlmError) -> Self {
        match error {
            LlmError::Http { status: 429, .. } => Self::RateLimited { retry_after: None },
            LlmError::Http { status, .. } if (500..=599).contains(status) => {
                Self::Server { status: *status }
            }
            LlmError::Http { .. } | LlmError::NotConfigured(_) => Self::ModelOrRequest,
            LlmError::Timeout => Self::Timeout,
            LlmError::Unauthorized => Self::Unauthorized,
            // The legacy error currently combines invalid JSON and transport errors. Treat it as
            // an invalid response until the client can classify transport errors independently;
            // cooling a whole provider on one model's malformed response is too aggressive.
            LlmError::Parse(_) => Self::InvalidResponse,
            LlmError::ToolAfterExecution(_) => Self::InvalidResponse,
            LlmError::StreamInterrupted { .. } => Self::StreamInterrupted,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureDisposition {
    IgnoredStaleLease,
    ModelOnly,
    RemainsHealthy,
    Cooling(Duration),
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderHealthSnapshot {
    Healthy,
    Cooling { remaining: Duration },
    HalfOpen { probe_in_flight: bool },
    Disabled,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProviderUnavailable {
    #[error("provider `{provider}` 正在冷却")]
    Cooling {
        provider: String,
        remaining: Duration,
    },
    #[error("provider `{provider}` 正在执行恢复探测")]
    ProbeInFlight { provider: String },
    #[error("provider `{provider}` 已禁用")]
    Disabled { provider: String },
    #[error("provider `{provider}` 未注册")]
    Unknown { provider: String },
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RouteError {
    #[error("没有满足能力要求的模型")]
    NoCompatibleModel,
    #[error("所有候选 Provider 暂不可用")]
    AllUnavailable {
        next_retry_after: Option<Duration>,
        cooling_count: usize,
        disabled_count: usize,
    },
}

#[derive(Debug)]
pub struct ProviderLease {
    provider_name: String,
    generation: u64,
    half_open_probe: bool,
}

impl ProviderLease {
    pub fn provider_name(&self) -> &str {
        &self.provider_name
    }

    pub fn is_half_open_probe(&self) -> bool {
        self.half_open_probe
    }
}

#[derive(Debug)]
enum ProviderStatus {
    Healthy,
    Open { until: Instant },
    HalfOpen { probe_in_flight: bool },
    Disabled,
}

#[derive(Debug)]
struct ProviderHealth {
    status: ProviderStatus,
    timeout_failures: u32,
    server_failures: u32,
    generation: u64,
}

impl Default for ProviderHealth {
    fn default() -> Self {
        Self {
            status: ProviderStatus::Healthy,
            timeout_failures: 0,
            server_failures: 0,
            generation: 0,
        }
    }
}

trait RouterClock: Send + Sync {
    fn now(&self) -> Instant;
}

struct SystemRouterClock;

impl RouterClock for SystemRouterClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

struct ProviderRouterInner {
    providers: HashMap<String, Arc<AgentProviderConfig>>,
    provider_priorities: HashMap<String, u32>,
    models: HashMap<String, AgentModelConfig>,
    legacy_provider_name: String,
    config: ProviderRoutingConfig,
    health: Mutex<HashMap<String, ProviderHealth>>,
    clock: Arc<dyn RouterClock>,
}

/// Shared fixed-priority provider router with cross-request cooldown state.
#[derive(Clone)]
pub struct ProviderRouter {
    inner: Arc<ProviderRouterInner>,
}

impl fmt::Debug for ProviderRouter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut providers: Vec<_> = self.inner.providers.keys().cloned().collect();
        providers.sort();
        formatter
            .debug_struct("ProviderRouter")
            .field("providers", &providers)
            .field("model_count", &self.inner.models.len())
            .field("routing_enabled", &self.inner.config.enabled)
            .finish()
    }
}

impl ProviderRouter {
    pub fn new(agent: &AgentConfig) -> Self {
        Self::new_with_clock(agent, Arc::new(SystemRouterClock))
    }

    fn new_with_clock(agent: &AgentConfig, clock: Arc<dyn RouterClock>) -> Self {
        let mut providers = HashMap::new();
        let mut priorities = HashMap::new();

        let mut legacy = agent.backend.clone();
        let legacy_provider_name = normalized_provider_name(&legacy.name);
        legacy.name = legacy_provider_name.clone();
        priorities.insert(legacy_provider_name.clone(), legacy.priority);
        providers.insert(legacy_provider_name.clone(), Arc::new(legacy));

        for configured in &agent.providers {
            let mut provider = configured.clone();
            let name = normalized_provider_name(&provider.name);
            provider.name = name.clone();
            priorities.insert(name.clone(), provider.priority);
            providers.insert(name, Arc::new(provider));
        }

        let health = providers
            .keys()
            .map(|name| (name.clone(), ProviderHealth::default()))
            .collect();
        let models = agent
            .models
            .iter()
            .cloned()
            .map(|model| (model.id.clone(), model))
            .collect();

        Self {
            inner: Arc::new(ProviderRouterInner {
                providers,
                provider_priorities: priorities,
                models,
                legacy_provider_name,
                config: agent.provider_routing.clone(),
                health: Mutex::new(health),
                clock,
            }),
        }
    }

    pub fn routing_config(&self) -> &ProviderRoutingConfig {
        &self.inner.config
    }

    /// Resolve logical model IDs, filter by capabilities and enforce provider priority.
    ///
    /// A compatible explicit selection is always attempted first, even when its provider has a
    /// lower fixed priority. Remaining fallbacks retain fixed provider priority and source order;
    /// provider health never changes that configured fallback order.
    pub fn candidates(
        &self,
        selected_model: &str,
        fallback_models: &[String],
        required_capabilities: &[&str],
    ) -> Vec<ModelTarget> {
        let selected_model = selected_model.trim();
        let mut seen = HashSet::new();
        if !selected_model.is_empty() {
            seen.insert(selected_model.to_string());
        }
        let selected = (!selected_model.is_empty())
            .then(|| self.resolve_model(selected_model, required_capabilities))
            .flatten();

        let mut resolved: Vec<(usize, ModelTarget)> = fallback_models
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|logical_id| !logical_id.is_empty())
            .enumerate()
            .filter(|(_, logical_id)| seen.insert((*logical_id).to_string()))
            .filter_map(|(source_order, logical_id)| {
                self.resolve_model(logical_id, required_capabilities)
                    .map(|target| (source_order, target))
            })
            .collect();

        if self.inner.config.enabled {
            resolved.sort_by_key(|(source_order, target)| {
                (
                    self.inner
                        .provider_priorities
                        .get(&target.provider_name)
                        .copied()
                        .unwrap_or(u32::MAX),
                    *source_order,
                )
            });
            let mut admitted_providers = HashSet::new();
            let max_providers = self.inner.config.max_provider_attempts.max(1) as usize;
            if let Some(target) = selected.as_ref() {
                admitted_providers.insert(target.provider_name.clone());
            }
            resolved.retain(|(_, target)| {
                admitted_providers.contains(&target.provider_name)
                    || (admitted_providers.len() < max_providers
                        && admitted_providers.insert(target.provider_name.clone()))
            });
        }
        selected
            .into_iter()
            .chain(resolved.into_iter().map(|(_, target)| target))
            .collect()
    }

    pub fn resolve_model(
        &self,
        logical_id: &str,
        required_capabilities: &[&str],
    ) -> Option<ModelTarget> {
        let Some(model) = self.inner.models.get(logical_id) else {
            // Legacy configurations allowed an empty model registry and sent the configured model
            // ID directly to `agent.backend`. Preserve that behaviour during router migration.
            if self.inner.models.is_empty() && !logical_id.trim().is_empty() {
                let provider = self
                    .inner
                    .providers
                    .get(&self.inner.legacy_provider_name)?
                    .clone();
                return Some(ModelTarget {
                    logical_id: logical_id.to_string(),
                    upstream_id: logical_id.to_string(),
                    provider_name: self.inner.legacy_provider_name.clone(),
                    capabilities: required_capabilities
                        .iter()
                        .map(|capability| (*capability).to_string())
                        .collect(),
                    provider,
                });
            }
            return None;
        };
        if required_capabilities
            .iter()
            .any(|required| !model.capabilities.iter().any(|actual| actual == required))
        {
            return None;
        }
        let provider_name = if model.provider.trim().is_empty() {
            self.inner.legacy_provider_name.clone()
        } else {
            normalized_provider_name(&model.provider)
        };
        let provider = self.inner.providers.get(&provider_name)?.clone();
        let upstream_id = if model.upstream_id.trim().is_empty() {
            model.id.clone()
        } else {
            model.upstream_id.clone()
        };
        Some(ModelTarget {
            logical_id: model.id.clone(),
            upstream_id,
            provider_name,
            capabilities: model.capabilities.clone(),
            provider,
        })
    }

    pub async fn acquire(
        &self,
        target: &ModelTarget,
    ) -> Result<ProviderLease, ProviderUnavailable> {
        if !self.inner.providers.contains_key(&target.provider_name) {
            return Err(ProviderUnavailable::Unknown {
                provider: target.provider_name.clone(),
            });
        }
        if !self.inner.config.enabled {
            let health = self.inner.health.lock().await;
            let generation = health
                .get(&target.provider_name)
                .map(|entry| entry.generation)
                .unwrap_or_default();
            return Ok(ProviderLease {
                provider_name: target.provider_name.clone(),
                generation,
                half_open_probe: false,
            });
        }

        let now = self.inner.clock.now();
        let mut health = self.inner.health.lock().await;
        let state =
            health
                .get_mut(&target.provider_name)
                .ok_or_else(|| ProviderUnavailable::Unknown {
                    provider: target.provider_name.clone(),
                })?;
        match &mut state.status {
            ProviderStatus::Healthy => Ok(ProviderLease {
                provider_name: target.provider_name.clone(),
                generation: state.generation,
                half_open_probe: false,
            }),
            ProviderStatus::Open { until } if *until > now => Err(ProviderUnavailable::Cooling {
                provider: target.provider_name.clone(),
                remaining: until.saturating_duration_since(now),
            }),
            ProviderStatus::Open { .. } => {
                state.generation = state.generation.wrapping_add(1);
                state.status = ProviderStatus::HalfOpen {
                    probe_in_flight: true,
                };
                Ok(ProviderLease {
                    provider_name: target.provider_name.clone(),
                    generation: state.generation,
                    half_open_probe: true,
                })
            }
            ProviderStatus::HalfOpen {
                probe_in_flight: true,
            } => Err(ProviderUnavailable::ProbeInFlight {
                provider: target.provider_name.clone(),
            }),
            ProviderStatus::HalfOpen {
                probe_in_flight: false,
            } => {
                state.generation = state.generation.wrapping_add(1);
                state.status = ProviderStatus::HalfOpen {
                    probe_in_flight: true,
                };
                Ok(ProviderLease {
                    provider_name: target.provider_name.clone(),
                    generation: state.generation,
                    half_open_probe: true,
                })
            }
            ProviderStatus::Disabled => Err(ProviderUnavailable::Disabled {
                provider: target.provider_name.clone(),
            }),
        }
    }

    pub async fn first_available(
        &self,
        targets: &[ModelTarget],
    ) -> Result<(ModelTarget, ProviderLease), RouteError> {
        if targets.is_empty() {
            return Err(RouteError::NoCompatibleModel);
        }
        let mut next_retry_after: Option<Duration> = None;
        let mut cooling_count = 0;
        let mut disabled_count = 0;
        let mut unavailable_providers = HashSet::new();
        for target in targets {
            if unavailable_providers.contains(&target.provider_name) {
                continue;
            }
            match self.acquire(target).await {
                Ok(lease) => return Ok((target.clone(), lease)),
                Err(ProviderUnavailable::Cooling { remaining, .. }) => {
                    unavailable_providers.insert(target.provider_name.clone());
                    cooling_count += 1;
                    next_retry_after = Some(
                        next_retry_after
                            .map(|current| current.min(remaining))
                            .unwrap_or(remaining),
                    );
                }
                Err(ProviderUnavailable::ProbeInFlight { .. }) => {
                    unavailable_providers.insert(target.provider_name.clone());
                    cooling_count += 1;
                }
                Err(ProviderUnavailable::Disabled { .. })
                | Err(ProviderUnavailable::Unknown { .. }) => {
                    unavailable_providers.insert(target.provider_name.clone());
                    disabled_count += 1;
                }
            }
        }
        Err(RouteError::AllUnavailable {
            next_retry_after,
            cooling_count,
            disabled_count,
        })
    }

    pub async fn record_success(&self, lease: ProviderLease) {
        if !self.inner.config.enabled {
            return;
        }
        let mut health = self.inner.health.lock().await;
        let Some(state) = health.get_mut(&lease.provider_name) else {
            return;
        };
        if state.generation != lease.generation {
            return;
        }
        state.generation = state.generation.wrapping_add(1);
        state.timeout_failures = 0;
        state.server_failures = 0;
        state.status = ProviderStatus::Healthy;
    }

    pub async fn record_failure(
        &self,
        lease: ProviderLease,
        failure: ProviderFailure,
    ) -> FailureDisposition {
        if !self.inner.config.enabled {
            return FailureDisposition::ModelOnly;
        }
        let mut health = self.inner.health.lock().await;
        let Some(state) = health.get_mut(&lease.provider_name) else {
            return FailureDisposition::IgnoredStaleLease;
        };
        if state.generation != lease.generation {
            return FailureDisposition::IgnoredStaleLease;
        }

        if failure == ProviderFailure::Unauthorized {
            state.generation = state.generation.wrapping_add(1);
            state.status = ProviderStatus::Disabled;
            return FailureDisposition::Disabled;
        }

        if matches!(
            failure,
            ProviderFailure::ModelOrRequest | ProviderFailure::InvalidResponse
        ) && !lease.half_open_probe
        {
            return FailureDisposition::ModelOnly;
        }

        let cooldown = match failure {
            ProviderFailure::RateLimited { retry_after } => Some(
                self.cooldown_duration(
                    retry_after
                        .unwrap_or_else(|| Duration::from_secs(self.inner.config.cooldown_429_sec)),
                    0,
                ),
            ),
            ProviderFailure::Timeout | ProviderFailure::Transport => {
                state.timeout_failures = state.timeout_failures.saturating_add(1);
                if lease.half_open_probe
                    || state.timeout_failures >= self.inner.config.timeout_failure_threshold.max(1)
                {
                    let exponent = state
                        .timeout_failures
                        .saturating_sub(self.inner.config.timeout_failure_threshold.max(1));
                    Some(self.cooldown_duration(
                        Duration::from_secs(self.inner.config.cooldown_timeout_sec),
                        exponent,
                    ))
                } else {
                    None
                }
            }
            ProviderFailure::Server { .. } | ProviderFailure::StreamInterrupted => {
                state.server_failures = state.server_failures.saturating_add(1);
                if lease.half_open_probe
                    || state.server_failures
                        >= self.inner.config.server_error_failure_threshold.max(1)
                {
                    let exponent = state
                        .server_failures
                        .saturating_sub(self.inner.config.server_error_failure_threshold.max(1));
                    Some(self.cooldown_duration(
                        Duration::from_secs(self.inner.config.cooldown_5xx_sec),
                        exponent,
                    ))
                } else {
                    None
                }
            }
            ProviderFailure::ModelOrRequest | ProviderFailure::InvalidResponse => {
                // A failed half-open probe cannot establish health even when the failure is
                // model-scoped, so reopen briefly and let another provider serve requests.
                Some(self.cooldown_duration(
                    Duration::from_secs(self.inner.config.half_open_after_sec),
                    0,
                ))
            }
            ProviderFailure::Unauthorized => unreachable!("handled above"),
        };

        match cooldown {
            Some(duration) => {
                state.generation = state.generation.wrapping_add(1);
                state.status = ProviderStatus::Open {
                    until: self.inner.clock.now() + duration,
                };
                FailureDisposition::Cooling(duration)
            }
            None => FailureDisposition::RemainsHealthy,
        }
    }

    pub async fn health_snapshot(&self, provider_name: &str) -> Option<ProviderHealthSnapshot> {
        let now = self.inner.clock.now();
        let health = self.inner.health.lock().await;
        let state = health.get(&normalized_provider_name(provider_name))?;
        Some(match &state.status {
            ProviderStatus::Healthy => ProviderHealthSnapshot::Healthy,
            ProviderStatus::Open { until } if *until > now => ProviderHealthSnapshot::Cooling {
                remaining: until.saturating_duration_since(now),
            },
            ProviderStatus::Open { .. } => ProviderHealthSnapshot::HalfOpen {
                probe_in_flight: false,
            },
            ProviderStatus::HalfOpen { probe_in_flight } => ProviderHealthSnapshot::HalfOpen {
                probe_in_flight: *probe_in_flight,
            },
            ProviderStatus::Disabled => ProviderHealthSnapshot::Disabled,
        })
    }

    /// Return every configured provider's public health state in fixed-priority order.
    ///
    /// Credentials and endpoint URLs are intentionally excluded from this snapshot.
    pub async fn health_snapshots(&self) -> Vec<(String, u32, ProviderHealthSnapshot)> {
        let now = self.inner.clock.now();
        let health = self.inner.health.lock().await;
        let mut snapshots: Vec<_> = health
            .iter()
            .map(|(name, state)| {
                let snapshot = match &state.status {
                    ProviderStatus::Healthy => ProviderHealthSnapshot::Healthy,
                    ProviderStatus::Open { until } if *until > now => {
                        ProviderHealthSnapshot::Cooling {
                            remaining: until.saturating_duration_since(now),
                        }
                    }
                    ProviderStatus::Open { .. } => ProviderHealthSnapshot::HalfOpen {
                        probe_in_flight: false,
                    },
                    ProviderStatus::HalfOpen { probe_in_flight } => {
                        ProviderHealthSnapshot::HalfOpen {
                            probe_in_flight: *probe_in_flight,
                        }
                    }
                    ProviderStatus::Disabled => ProviderHealthSnapshot::Disabled,
                };
                let priority = self
                    .inner
                    .provider_priorities
                    .get(name)
                    .copied()
                    .unwrap_or(u32::MAX);
                (name.clone(), priority, snapshot)
            })
            .collect();
        snapshots.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0)));
        snapshots
    }

    fn cooldown_duration(&self, base: Duration, exponent: u32) -> Duration {
        let factor = 2_u64.saturating_pow(exponent.min(20));
        let backoff = base.saturating_mul(factor as u32);
        let half_open_floor = Duration::from_secs(self.inner.config.half_open_after_sec);
        backoff.max(half_open_floor).min(Duration::from_secs(
            self.inner.config.max_cooldown_sec.max(1),
        ))
    }
}

fn normalized_provider_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        LEGACY_PROVIDER_NAME.to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmiobot_config::{AgentModelConfig, AgentProviderConfig};
    use std::sync::Mutex as StdMutex;

    struct ManualClock {
        offset: StdMutex<Duration>,
        base: Instant,
    }

    impl ManualClock {
        fn advance(&self, duration: Duration) {
            let mut offset = self.offset.lock().expect("clock lock");
            *offset += duration;
        }
    }

    impl RouterClock for ManualClock {
        fn now(&self) -> Instant {
            self.base + *self.offset.lock().expect("clock lock")
        }
    }

    fn provider(name: &str, priority: u32) -> AgentProviderConfig {
        AgentProviderConfig {
            name: name.into(),
            url: format!("https://{name}.example/v1"),
            api_key: "test-key".into(),
            api_type: "chat_completions".into(),
            priority,
        }
    }

    fn model(id: &str, provider: &str, capabilities: &[&str]) -> AgentModelConfig {
        AgentModelConfig {
            id: id.into(),
            label: id.into(),
            capabilities: capabilities.iter().map(ToString::to_string).collect(),
            provider: provider.into(),
            upstream_id: format!("upstream-{id}"),
        }
    }

    fn test_agent() -> AgentConfig {
        let mut agent = AgentConfig {
            backend: provider("openrouter", 10),
            providers: vec![provider("nvidia", 20), provider("azure", 30)],
            models: vec![
                model("primary", "openrouter", &["chat", "tools", "stream"]),
                model("azure-chat", "azure", &["chat"]),
                model("nvidia-tools", "nvidia", &["chat", "tools", "stream"]),
            ],
            ..AgentConfig::default()
        };
        agent.provider_routing.enabled = true;
        agent.provider_routing.timeout_failure_threshold = 2;
        agent.provider_routing.server_error_failure_threshold = 2;
        agent.provider_routing.cooldown_429_sec = 60;
        agent.provider_routing.cooldown_timeout_sec = 20;
        agent.provider_routing.cooldown_5xx_sec = 30;
        agent.provider_routing.max_cooldown_sec = 600;
        agent.provider_routing.half_open_after_sec = 1;
        agent
    }

    fn router_with_clock() -> (ProviderRouter, Arc<ManualClock>) {
        let clock = Arc::new(ManualClock {
            offset: StdMutex::new(Duration::ZERO),
            base: Instant::now(),
        });
        (
            ProviderRouter::new_with_clock(&test_agent(), clock.clone()),
            clock,
        )
    }

    #[test]
    fn default_selection_keeps_fixed_provider_fallback_order() {
        let router = ProviderRouter::new(&test_agent());
        let candidates = router.candidates(
            "primary",
            &["azure-chat".into(), "nvidia-tools".into()],
            &["chat"],
        );
        let ids: Vec<_> = candidates
            .iter()
            .map(|target| target.logical_id.as_str())
            .collect();
        assert_eq!(ids, vec!["primary", "nvidia-tools", "azure-chat"]);
        assert_eq!(candidates[0].upstream_id, "upstream-primary");
    }

    #[test]
    fn explicit_lower_priority_selection_is_first_and_not_duplicated() {
        let router = ProviderRouter::new(&test_agent());
        let candidates = router.candidates(
            "nvidia-tools",
            &["azure-chat".into(), "nvidia-tools".into(), "primary".into()],
            &["chat"],
        );
        assert_eq!(
            candidates
                .iter()
                .map(|target| target.logical_id.as_str())
                .collect::<Vec<_>>(),
            vec!["nvidia-tools", "primary", "azure-chat"]
        );
    }

    #[test]
    fn incompatible_selection_degrades_to_fixed_provider_order() {
        let router = ProviderRouter::new(&test_agent());
        let tools = router.candidates(
            "azure-chat",
            &["nvidia-tools".into(), "primary".into()],
            &["chat", "tools"],
        );
        assert_eq!(
            tools
                .iter()
                .map(|target| target.logical_id.as_str())
                .collect::<Vec<_>>(),
            vec!["primary", "nvidia-tools"]
        );
    }

    #[test]
    fn selected_provider_counts_once_toward_attempt_limit() {
        let mut agent = test_agent();
        agent.provider_routing.max_provider_attempts = 2;
        let router = ProviderRouter::new(&agent);
        let candidates = router.candidates(
            "nvidia-tools",
            &["nvidia-tools".into(), "azure-chat".into(), "primary".into()],
            &["chat"],
        );

        assert_eq!(
            candidates
                .iter()
                .map(|target| target.logical_id.as_str())
                .collect::<Vec<_>>(),
            vec!["nvidia-tools", "primary"]
        );
    }

    #[test]
    fn empty_model_registry_keeps_legacy_backend_compatible() {
        let mut agent = test_agent();
        agent.models.clear();
        let router = ProviderRouter::new(&agent);
        let targets = router.candidates("legacy-upstream-id", &[], &["chat"]);

        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].logical_id, "legacy-upstream-id");
        assert_eq!(targets[0].upstream_id, "legacy-upstream-id");
        assert_eq!(targets[0].provider_name, "openrouter");
        assert!(targets[0].supports("chat"));
    }

    #[tokio::test]
    async fn rate_limit_immediately_cools_and_skips_primary() {
        let (router, _) = router_with_clock();
        let targets = router.candidates(
            "primary",
            &["nvidia-tools".into(), "azure-chat".into()],
            &["chat"],
        );
        let primary = targets[0].clone();
        let lease = router.acquire(&primary).await.expect("primary lease");
        let disposition = router
            .record_failure(
                lease,
                ProviderFailure::RateLimited {
                    retry_after: Some(Duration::from_secs(45)),
                },
            )
            .await;
        assert_eq!(
            disposition,
            FailureDisposition::Cooling(Duration::from_secs(45))
        );

        let (next, _) = router.first_available(&targets).await.expect("fallback");
        assert_eq!(next.provider_name, "nvidia");
    }

    #[tokio::test]
    async fn timeout_threshold_and_half_open_single_probe() {
        let (router, clock) = router_with_clock();
        let target = router.resolve_model("primary", &["chat"]).expect("target");

        let first = router.acquire(&target).await.expect("first");
        assert_eq!(
            router.record_failure(first, ProviderFailure::Timeout).await,
            FailureDisposition::RemainsHealthy
        );
        let second = router.acquire(&target).await.expect("second");
        assert_eq!(
            router
                .record_failure(second, ProviderFailure::Timeout)
                .await,
            FailureDisposition::Cooling(Duration::from_secs(20))
        );
        assert!(matches!(
            router.acquire(&target).await,
            Err(ProviderUnavailable::Cooling { .. })
        ));

        clock.advance(Duration::from_secs(21));
        assert_eq!(
            router.health_snapshot("openrouter").await,
            Some(ProviderHealthSnapshot::HalfOpen {
                probe_in_flight: false
            })
        );
        let probe = router.acquire(&target).await.expect("probe");
        assert!(probe.is_half_open_probe());
        assert!(matches!(
            router.acquire(&target).await,
            Err(ProviderUnavailable::ProbeInFlight { .. })
        ));
        router.record_success(probe).await;
        assert_eq!(
            router.health_snapshot("openrouter").await,
            Some(ProviderHealthSnapshot::Healthy)
        );
    }

    #[tokio::test]
    async fn unauthorized_disables_provider() {
        let (router, _) = router_with_clock();
        let target = router
            .resolve_model("nvidia-tools", &["chat"])
            .expect("target");
        let lease = router.acquire(&target).await.expect("lease");
        assert_eq!(
            router
                .record_failure(lease, ProviderFailure::Unauthorized)
                .await,
            FailureDisposition::Disabled
        );
        assert!(matches!(
            router.acquire(&target).await,
            Err(ProviderUnavailable::Disabled { .. })
        ));
    }

    #[tokio::test]
    async fn public_health_snapshots_are_priority_ordered_and_redacted() {
        let (router, _) = router_with_clock();
        let target = router
            .resolve_model("nvidia-tools", &["chat"])
            .expect("target");
        let lease = router.acquire(&target).await.expect("lease");
        let _ = router
            .record_failure(lease, ProviderFailure::Unauthorized)
            .await;

        let snapshots = router.health_snapshots().await;
        assert_eq!(
            snapshots
                .iter()
                .map(|(name, priority, _)| (name.as_str(), *priority))
                .collect::<Vec<_>>(),
            vec![("openrouter", 10), ("nvidia", 20), ("azure", 30)]
        );
        assert!(matches!(snapshots[1].2, ProviderHealthSnapshot::Disabled));
    }

    #[tokio::test]
    async fn all_cooling_returns_earliest_retry_without_probe() {
        let (router, _) = router_with_clock();
        let targets = router.candidates(
            "primary",
            &["nvidia-tools".into(), "azure-chat".into()],
            &["chat"],
        );
        for (index, target) in targets.iter().enumerate() {
            let lease = router.acquire(target).await.expect("lease");
            let _ = router
                .record_failure(
                    lease,
                    ProviderFailure::RateLimited {
                        retry_after: Some(Duration::from_secs(30 + index as u64)),
                    },
                )
                .await;
        }
        let error = router
            .first_available(&targets)
            .await
            .expect_err("all unavailable");
        assert!(matches!(
            error,
            RouteError::AllUnavailable {
                next_retry_after: Some(_),
                cooling_count: 3,
                disabled_count: 0
            }
        ));
    }
}
