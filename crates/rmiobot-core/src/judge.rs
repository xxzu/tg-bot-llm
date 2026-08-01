use async_trait::async_trait;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUpJudgeInput {
    pub last_bot_output: String,
    pub original_user_message: String,
    pub new_user_message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JudgeSource {
    LocalCandle,
    Heuristic,
    RemoteLlm,
    FailOpen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelevanceVerdict {
    pub relevant: bool,
    pub reason: Option<String>,
    pub source: JudgeSource,
}

#[async_trait]
pub trait FollowUpJudge: Send + Sync {
    async fn evaluate(&self, input: FollowUpJudgeInput) -> RelevanceVerdict;
}

/// Fail-open stub: always relevant (gemini semantics).
pub struct FailOpenJudge;

#[async_trait]
impl FollowUpJudge for FailOpenJudge {
    async fn evaluate(&self, _input: FollowUpJudgeInput) -> RelevanceVerdict {
        RelevanceVerdict {
            relevant: true,
            reason: None,
            source: JudgeSource::FailOpen,
        }
    }
}
