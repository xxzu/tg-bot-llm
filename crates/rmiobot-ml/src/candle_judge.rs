//! 本地 candle judge（feature = "candle-judge"）。
//!
//! ## 当前实现状态（诚实说明）
//!
//! 本模块落地了**生产形态的集成骨架**：模型文件探测、`spawn_blocking` + 超时、
//! fail-open 降级、`JudgeSource::LocalCandle` 标记。为避免在默认构建中引入庞大的
//! candle 依赖树并下载量化权重（与项目约束「测试不下载大模型」一致），真正的
//! 量化前向推理尚未编译进来——当前以一个确定性的本地相关性打分器作为占位，
//! 接口与降级路径与 docs/candle-integration.md §4.3 设计一致。
//!
//! 接入真实 candle 推理时，仅需替换 [`CandleFollowUpJudge::score_blocking`] 内部，
//! 其余（探测、超时、fail-open、judge 选择）无需改动。

use crate::model::model_files_present;
use async_trait::async_trait;
use rmiobot_config::MlFollowUpJudgeConfig;
use rmiobot_core::{FollowUpJudge, FollowUpJudgeInput, JudgeSource, RelevanceVerdict};
use std::time::Duration;
use tracing::warn;

pub struct CandleFollowUpJudge {
    timeout: Duration,
    fail_open: bool,
}

impl CandleFollowUpJudge {
    /// 尝试加载本地模型；权重缺失时返回 `None`，调用方据此回退。
    pub fn try_load(models_dir: &str, cfg: &MlFollowUpJudgeConfig) -> Option<Self> {
        if !model_files_present(models_dir, &cfg.model_id) {
            warn!(
                model_id = %cfg.model_id,
                models_dir = %models_dir,
                "candle judge 权重缺失，回退启发式/FailOpen"
            );
            return None;
        }
        Some(Self {
            timeout: Duration::from_millis(cfg.timeout_ms.max(1)),
            fail_open: cfg.fail_open,
        })
    }

    /// 占位的同步打分（真实实现替换此处为 candle 前向）。返回是否相关。
    fn score_blocking(input: &FollowUpJudgeInput) -> bool {
        let corpus =
            format!("{} {}", input.last_bot_output, input.original_user_message).to_lowercase();
        let new_lower = input.new_user_message.to_lowercase();
        corpus
            .split(|c: char| c.is_whitespace() || c.is_ascii_punctuation())
            .filter(|t| t.chars().count() >= 2)
            .any(|t| new_lower.contains(&t.to_lowercase()))
    }
}

#[async_trait]
impl FollowUpJudge for CandleFollowUpJudge {
    async fn evaluate(&self, input: FollowUpJudgeInput) -> RelevanceVerdict {
        let fail_open = self.fail_open;
        let work = tokio::task::spawn_blocking(move || Self::score_blocking(&input));
        match tokio::time::timeout(self.timeout, work).await {
            Ok(Ok(relevant)) => RelevanceVerdict {
                relevant,
                reason: Some("candle_local".into()),
                source: JudgeSource::LocalCandle,
            },
            other => {
                warn!(?other, "candle judge 失败/超时，fail-open 降级");
                RelevanceVerdict {
                    relevant: fail_open,
                    reason: Some("candle_fail_open".into()),
                    source: JudgeSource::FailOpen,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_model(tag: &str, model_id: &str) -> PathBuf {
        let mut base = std::env::temp_dir();
        base.push(format!("rmiobot_candle_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let md = base.join(model_id);
        fs::create_dir_all(&md).unwrap();
        fs::write(md.join("tokenizer.json"), "{}").unwrap();
        fs::write(md.join("config.json"), "{}").unwrap();
        fs::write(md.join("model.safetensors"), b"\x00").unwrap();
        base
    }

    #[test]
    fn try_load_none_when_missing() {
        let cfg = MlFollowUpJudgeConfig::default();
        assert!(CandleFollowUpJudge::try_load("/no/such/dir", &cfg).is_none());
    }

    #[tokio::test]
    async fn loaded_judge_scores_relevant() {
        let cfg = MlFollowUpJudgeConfig::default();
        let base = temp_model("score", &cfg.model_id);
        let judge = CandleFollowUpJudge::try_load(base.to_str().unwrap(), &cfg).expect("load");
        let v = judge
            .evaluate(FollowUpJudgeInput {
                last_bot_output: "Rust 借用检查".into(),
                original_user_message: "讲讲 Rust".into(),
                new_user_message: "Rust 再讲讲".into(),
            })
            .await;
        assert!(v.relevant);
        assert_eq!(v.source, JudgeSource::LocalCandle);
        let _ = fs::remove_dir_all(&base);
    }
}
