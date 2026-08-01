use async_trait::async_trait;
use rmiobot_config::MlConfig;
use rmiobot_core::{
    FailOpenJudge, FollowUpJudge, FollowUpJudgeInput, JudgeSource, RelevanceVerdict,
};
use std::sync::Arc;

/// 无权重启发式 judge：基于关键词与字符重叠，单测无需下载模型。
pub struct HeuristicFollowUpJudge {
    fail_open: bool,
}

impl HeuristicFollowUpJudge {
    pub fn new(fail_open: bool) -> Self {
        Self { fail_open }
    }

    fn evaluate_sync(&self, input: &FollowUpJudgeInput) -> RelevanceVerdict {
        let new_msg = input.new_user_message.trim();
        if new_msg.is_empty() {
            return self.verdict(false, Some("empty"));
        }

        let unrelated_markers = [
            "天气",
            "股票",
            "比特币",
            "足球",
            "NBA",
            " unrelated ",
            "随便聊聊",
        ];
        if unrelated_markers.iter().any(|m| new_msg.contains(m)) {
            return self.verdict(false, Some("topic_marker"));
        }

        let corpus =
            format!("{} {}", input.last_bot_output, input.original_user_message).to_lowercase();
        let new_lower = new_msg.to_lowercase();

        let tokens: Vec<String> = corpus
            .split(|c: char| c.is_whitespace() || c.is_ascii_punctuation())
            .filter(|t| t.chars().count() >= 2)
            .map(str::to_lowercase)
            .collect();

        if tokens.is_empty() {
            return self.verdict(true, Some("no_context_tokens"));
        }

        let overlap = tokens.iter().any(|t| new_lower.contains(t));
        if overlap {
            return self.verdict(true, Some("token_overlap"));
        }

        if new_msg.chars().count() <= 4 {
            return self.verdict(true, Some("short_reply"));
        }

        if self.fail_open {
            return self.verdict(true, Some("fail_open"));
        }
        self.verdict(false, Some("no_overlap"))
    }

    fn verdict(&self, relevant: bool, reason: Option<&str>) -> RelevanceVerdict {
        RelevanceVerdict {
            relevant,
            reason: reason.map(str::to_string),
            source: JudgeSource::Heuristic,
        }
    }
}

#[async_trait]
impl FollowUpJudge for HeuristicFollowUpJudge {
    async fn evaluate(&self, input: FollowUpJudgeInput) -> RelevanceVerdict {
        self.evaluate_sync(&input)
    }
}

/// judge 选择策略：
/// - `ml.enabled=false` → [`FailOpenJudge`]（gemini 默认语义）。
/// - `ml.enabled=true` 且启用 `candle-judge` 特性且本地模型权重就位 →
///   `CandleFollowUpJudge`（本地推理路径）。
/// - 否则 → [`HeuristicFollowUpJudge`]（无权重启发式，不下载模型）。
pub fn build_follow_up_judge(ml: &MlConfig) -> Arc<dyn FollowUpJudge> {
    if !ml.enabled {
        return Arc::new(FailOpenJudge);
    }

    #[cfg(feature = "candle-judge")]
    {
        if let Some(judge) =
            crate::candle_judge::CandleFollowUpJudge::try_load(&ml.models_dir, &ml.follow_up_judge)
        {
            return Arc::new(judge);
        }
    }

    Arc::new(HeuristicFollowUpJudge::new(ml.follow_up_judge.fail_open))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unrelated_topic_marked_irrelevant() {
        let judge = HeuristicFollowUpJudge::new(false);
        let v = judge
            .evaluate(FollowUpJudgeInput {
                last_bot_output: "Rust 所有权很清晰".into(),
                original_user_message: "讲讲 Rust".into(),
                new_user_message: "今天天气怎么样".into(),
            })
            .await;
        assert!(!v.relevant);
        assert_eq!(v.source, JudgeSource::Heuristic);
    }

    #[tokio::test]
    async fn overlapping_follow_up_relevant() {
        let judge = HeuristicFollowUpJudge::new(false);
        let v = judge
            .evaluate(FollowUpJudgeInput {
                last_bot_output: "Rust 所有权通过借用检查".into(),
                original_user_message: "Rust 是什么".into(),
                new_user_message: "Rust 借用规则再讲讲".into(),
            })
            .await;
        assert!(v.relevant);
    }

    #[test]
    fn build_disabled_uses_fail_open() {
        let cfg = MlConfig {
            enabled: false,
            ..MlConfig::default()
        };
        let judge = build_follow_up_judge(&cfg);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let v = rt.block_on(judge.evaluate(FollowUpJudgeInput {
            last_bot_output: "x".into(),
            original_user_message: "y".into(),
            new_user_message: "天气".into(),
        }));
        assert!(v.relevant);
        assert_eq!(v.source, JudgeSource::FailOpen);
    }
}
