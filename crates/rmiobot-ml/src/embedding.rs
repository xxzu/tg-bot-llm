use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use rmiobot_config::{AgentConfig, AgentProviderConfig, MlEmbeddingsConfig};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[async_trait]
pub trait EmbeddingModel: Send + Sync {
    async fn embed_query(&self, text: &str) -> Result<Vec<f32>>;
    async fn embed_documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    fn dimension(&self) -> usize;
    fn model_id(&self) -> &str;
}

#[derive(Clone)]
pub struct RemoteEmbeddingModel {
    client: reqwest::Client,
    endpoint: String,
    api_key: String,
    model_id: String,
    dimension: usize,
    batch_size: usize,
    query_input_type: String,
    document_input_type: String,
}

impl RemoteEmbeddingModel {
    pub fn from_config(agent: &AgentConfig, config: &MlEmbeddingsConfig) -> Result<Self> {
        let provider = find_provider(agent, &config.provider)
            .ok_or_else(|| anyhow!("未找到 embedding Provider 配置: {}", config.provider.trim()))?;
        let endpoint = embeddings_endpoint(&provider.url);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(config.timeout_ms.max(1)))
            .build()
            .context("创建 embedding HTTP client 失败")?;
        Ok(Self {
            client,
            endpoint,
            api_key: provider.api_key.clone(),
            model_id: config.model_id.clone(),
            dimension: config.dimension,
            batch_size: config.batch_size.max(1),
            query_input_type: config.query_input_type.clone(),
            document_input_type: config.document_input_type.clone(),
        })
    }

    async fn embed(&self, texts: &[String], input_type: &str) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let mut all = Vec::with_capacity(texts.len());
        for batch in texts.chunks(self.batch_size) {
            let request = self.client.post(&self.endpoint);
            let request = if self.api_key.trim().eq_ignore_ascii_case("none") {
                request
            } else {
                request.bearer_auth(self.api_key.trim())
            };
            let response = request
                .json(&EmbeddingRequest {
                    model: &self.model_id,
                    input: batch,
                    encoding_format: "float",
                    input_type,
                })
                .send()
                .await
                .context("embedding 请求失败")?;
            let status = response.status();
            let body = response.text().await.context("读取 embedding 响应失败")?;
            if !status.is_success() {
                return Err(anyhow!(
                    "embedding HTTP {}: {}",
                    status.as_u16(),
                    truncate(&body, 500)
                ));
            }
            let mut parsed: EmbeddingResponse =
                serde_json::from_str(&body).context("解析 embedding 响应失败")?;
            parsed.data.sort_by_key(|item| item.index);
            if parsed.data.len() != batch.len() {
                return Err(anyhow!(
                    "embedding 数量不匹配: expected={} got={}",
                    batch.len(),
                    parsed.data.len()
                ));
            }
            for item in parsed.data {
                all.push(validate_and_normalize(item.embedding, self.dimension)?);
            }
        }
        Ok(all)
    }
}

#[async_trait]
impl EmbeddingModel for RemoteEmbeddingModel {
    async fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        let vectors = self
            .embed(&[text.trim().to_string()], &self.query_input_type)
            .await?;
        vectors
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("embedding 响应为空"))
    }

    async fn embed_documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.embed(texts, &self.document_input_type).await
    }

    fn dimension(&self) -> usize {
        self.dimension
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }
}

fn find_provider<'a>(
    agent: &'a AgentConfig,
    provider_name: &str,
) -> Option<&'a AgentProviderConfig> {
    let name = provider_name.trim();
    if agent.backend.name.trim() == name {
        return Some(&agent.backend);
    }
    agent
        .providers
        .iter()
        .find(|provider| provider.name.trim() == name)
}

fn embeddings_endpoint(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/embeddings") {
        base.to_string()
    } else {
        format!("{base}/embeddings")
    }
}

fn validate_and_normalize(mut vector: Vec<f32>, dimension: usize) -> Result<Vec<f32>> {
    if vector.len() != dimension {
        return Err(anyhow!(
            "embedding 维度不匹配: expected={dimension} got={}",
            vector.len()
        ));
    }
    if vector.iter().any(|value| !value.is_finite()) {
        return Err(anyhow!("embedding 包含非有限数值"));
    }
    let norm = vector
        .iter()
        .map(|value| f64::from(*value) * f64::from(*value))
        .sum::<f64>()
        .sqrt();
    if norm <= f64::EPSILON {
        return Err(anyhow!("embedding 是零向量"));
    }
    let inverse = (1.0 / norm) as f32;
    vector.iter_mut().for_each(|value| *value *= inverse);
    Ok(vector)
}

fn truncate(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

#[derive(Serialize)]
struct EmbeddingRequest<'a> {
    model: &'a str,
    input: &'a [String],
    encoding_format: &'static str,
    input_type: &'a str,
}

#[derive(Deserialize)]
struct EmbeddingResponse {
    data: Vec<EmbeddingItem>,
}

#[derive(Deserialize)]
struct EmbeddingItem {
    index: usize,
    embedding: Vec<f32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_appends_embeddings_once() {
        assert_eq!(
            embeddings_endpoint("https://example.com/v1"),
            "https://example.com/v1/embeddings"
        );
        assert_eq!(
            embeddings_endpoint("https://example.com/v1/embeddings/"),
            "https://example.com/v1/embeddings"
        );
    }

    #[test]
    fn vectors_are_validated_and_normalized() {
        let vector = validate_and_normalize(vec![3.0, 4.0], 2).expect("vector");
        assert!((vector[0] - 0.6).abs() < 1e-6);
        assert!((vector[1] - 0.8).abs() < 1e-6);
        assert!(validate_and_normalize(vec![1.0], 2).is_err());
        assert!(validate_and_normalize(vec![0.0, 0.0], 2).is_err());
    }
}
