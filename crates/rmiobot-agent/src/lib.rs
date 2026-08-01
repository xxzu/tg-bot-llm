#![deny(unused_must_use)]

mod client;
mod dispatcher;
mod history;
mod model_health;
mod model_selection;
mod output_guard;
mod provider_router;
mod stream;
mod tool_loop;
mod tools;

pub use client::{LlmChatRequest, LlmError, OpenAiClient, RoutedLlmError};
pub use dispatcher::{
    build_dispatcher, build_dispatcher_with_history, build_dispatcher_with_runtime,
    build_dispatcher_with_runtime_client, LlmDispatcher,
};
pub use history::{compress_history, HistoryProvider, HistorySearchQuery, HistorySearchResult};
pub use model_health::{ModelHealthRegistry, ModelHealthStatus};
pub use model_selection::ModelSelector;
pub use provider_router::{
    FailureDisposition, ModelTarget, ProviderFailure, ProviderHealthSnapshot, ProviderLease,
    ProviderRouter, ProviderUnavailable, RouteError,
};
pub use stream::{parse_sse_line, SseDecoder, SseEvent};
pub use tool_loop::{
    demo_moderation_tools, run_tool_loop, run_tool_loop_stream, HistoryTurn, ToolCall,
    ToolLoopError, ToolLoopRequest, ToolSpec, ToolStreamTimeouts,
};
pub use tools::{
    build_executor, build_executor_with_context, build_tool_specs, build_tool_specs_with_runtime,
    truncate_fetch_body, ModerationRuntime, ToolExecutionContext,
};
