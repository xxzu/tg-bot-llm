use crate::client::LlmError;
use crate::ProviderUnavailable;
use rmiobot_config::AgentConfig;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelHealthStatus {
    Unknown,
    Checking,
    Healthy,
    RateLimited,
    Timeout,
    Retired,
    Unavailable,
}

impl ModelHealthStatus {
    fn retry_after(self) -> Duration {
        match self {
            Self::Unknown => Duration::ZERO,
            Self::Checking => Duration::from_secs(60),
            Self::Healthy => Duration::from_secs(300),
            Self::RateLimited => Duration::from_secs(300),
            Self::Timeout => Duration::from_secs(600),
            Self::Retired => Duration::from_secs(86_400),
            Self::Unavailable => Duration::from_secs(300),
        }
    }
}

#[derive(Debug, Clone)]
struct ModelHealthEntry {
    status: ModelHealthStatus,
    next_probe_at: Instant,
}

#[derive(Clone, Debug)]
pub struct ModelHealthRegistry {
    entries: Arc<Mutex<HashMap<String, ModelHealthEntry>>>,
}

impl ModelHealthRegistry {
    pub fn new(agent: &AgentConfig) -> Self {
        let now = Instant::now();
        let entries = agent
            .models
            .iter()
            .map(|model| {
                (
                    model.id.clone(),
                    ModelHealthEntry {
                        status: ModelHealthStatus::Unknown,
                        next_probe_at: now,
                    },
                )
            })
            .collect();
        Self {
            entries: Arc::new(Mutex::new(entries)),
        }
    }

    pub async fn snapshot(&self, model_id: &str) -> ModelHealthStatus {
        self.entries
            .lock()
            .await
            .get(model_id)
            .map(|entry| entry.status)
            .unwrap_or(ModelHealthStatus::Unknown)
    }

    pub async fn snapshots(&self, model_ids: &[String]) -> HashMap<String, ModelHealthStatus> {
        let entries = self.entries.lock().await;
        model_ids
            .iter()
            .map(|model_id| {
                (
                    model_id.clone(),
                    entries
                        .get(model_id)
                        .map(|entry| entry.status)
                        .unwrap_or(ModelHealthStatus::Unknown),
                )
            })
            .collect()
    }

    /// Atomically claims models whose cached result expired so concurrent menu opens do not
    /// duplicate probes.
    pub async fn claim_due(&self, model_ids: &[String]) -> Vec<String> {
        let now = Instant::now();
        let mut entries = self.entries.lock().await;
        let mut due = Vec::new();
        for model_id in model_ids {
            let entry = entries
                .entry(model_id.clone())
                .or_insert_with(|| ModelHealthEntry {
                    status: ModelHealthStatus::Unknown,
                    next_probe_at: now,
                });
            if entry.next_probe_at <= now {
                entry.status = ModelHealthStatus::Checking;
                entry.next_probe_at = now + ModelHealthStatus::Checking.retry_after();
                due.push(model_id.clone());
            }
        }
        due
    }

    pub async fn record_success(&self, model_id: &str) {
        self.record(model_id, ModelHealthStatus::Healthy).await;
    }

    pub async fn record_llm_error(&self, model_id: &str, error: &LlmError) {
        let status = match error {
            LlmError::Http { status: 429, .. } => ModelHealthStatus::RateLimited,
            LlmError::Http {
                status: 404 | 410, ..
            } => ModelHealthStatus::Retired,
            LlmError::Timeout => ModelHealthStatus::Timeout,
            LlmError::Unauthorized | LlmError::NotConfigured(_) => ModelHealthStatus::Unavailable,
            LlmError::Http { .. }
            | LlmError::Unavailable(_)
            | LlmError::Parse(_)
            | LlmError::ToolAfterExecution(_)
            | LlmError::StreamInterrupted { .. } => ModelHealthStatus::Unavailable,
        };
        self.record(model_id, status).await;
    }

    pub async fn record_provider_unavailable(&self, model_id: &str, error: &ProviderUnavailable) {
        let status = match error {
            ProviderUnavailable::Cooling { .. } => ModelHealthStatus::RateLimited,
            ProviderUnavailable::ProbeInFlight { .. } => ModelHealthStatus::Checking,
            ProviderUnavailable::Disabled { .. } | ProviderUnavailable::Unknown { .. } => {
                ModelHealthStatus::Unavailable
            }
        };
        self.record(model_id, status).await;
    }

    async fn record(&self, model_id: &str, status: ModelHealthStatus) {
        let now = Instant::now();
        self.entries.lock().await.insert(
            model_id.to_string(),
            ModelHealthEntry {
                status,
                next_probe_at: now + status.retry_after(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn claims_unknown_once_and_updates_from_results() {
        let mut agent = AgentConfig::default();
        agent.models.push(rmiobot_config::AgentModelConfig {
            id: "model".into(),
            provider: String::new(),
            upstream_id: String::new(),
            label: String::new(),
            vision: false,
        });
        let registry = ModelHealthRegistry::new(&agent);
        assert_eq!(registry.claim_due(&["model".into()]).await, vec!["model"]);
        assert!(registry.claim_due(&["model".into()]).await.is_empty());
        registry.record_success("model").await;
        assert_eq!(registry.snapshot("model").await, ModelHealthStatus::Healthy);
        registry
            .record_llm_error(
                "model",
                &LlmError::Http {
                    status: 410,
                    body: String::new(),
                },
            )
            .await;
        assert_eq!(registry.snapshot("model").await, ModelHealthStatus::Retired);
    }
}
