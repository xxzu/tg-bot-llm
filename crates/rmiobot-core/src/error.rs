use thiserror::Error;

#[derive(Debug, Error)]
pub enum PipelineError {
    #[error("模型响应超时，请重试或换模型")]
    LlmTimeout,
    #[error("群 AI 回复已关闭")]
    AiDisabled,
    #[error("续聊判定失败")]
    JudgeFailed,
}

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("请求超时")]
    Timeout,
    #[error("API 密钥无效")]
    Unauthorized,
}

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("工具 {0} 执行失败")]
    ToolFailed(String),
    #[error("工具循环超时")]
    ToolLoopTimeout,
}

#[derive(Debug, Error)]
pub enum MlError {
    #[error("模型加载失败: {0}")]
    ModelLoad(String),
    #[error("推理超时")]
    InferenceTimeout,
}
