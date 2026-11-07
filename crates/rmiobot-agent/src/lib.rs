#![deny(unused_must_use)]

mod client;
mod cue;
mod dispatcher;
mod history;
mod invoker;
mod memory;
mod memory_extract;
mod model_health;
mod model_selection;
mod output_guard;
pub mod prompt;
mod provider_router;
mod stream;
mod tool_loop;
mod tools;

pub use history::{compress_history, HistoryProvider, HistorySearchQuery, HistorySearchResult};
pub use cue::{render_cue_section, CueHint, CueProvider, MAX_INJECTED_CUES};
pub use invoker::{InvocationError, LlmRuntime};
pub use memory::{
    PersonalMemoryContext, PersonalMemoryFact, PersonalMemoryProvider, SelfMemoryFact,
};
pub use memory_extract::{
    MemoryExtraction, MemoryExtractionAction, MemoryExtractionOutcome, MemoryExtractionScope,
};
pub(crate) use model_health::ModelHealthRegistry;
pub use model_health::ModelHealthStatus;
pub use model_selection::ModelSelector;
pub use provider_router::ProviderHealthSnapshot;
pub(crate) use provider_router::{
    ModelTarget, ProviderFailure, ProviderRouter, ProviderUnavailable,
};
pub use stream::{parse_sse_line, SseDecoder, SseEvent};
pub use tool_loop::{
    demo_moderation_tools, run_tool_loop, run_tool_loop_stream, HistoryTurn, ToolCall,
    ToolLoopError, ToolLoopRequest, ToolSpec, ToolStreamTimeouts,
};
pub use tools::{
    build_executor, build_executor_with_context, build_tool_specs, build_tool_specs_with_runtime,
    truncate_fetch_body, ModerationRuntime, StickerRuntime, ToolExecutionContext,
};
