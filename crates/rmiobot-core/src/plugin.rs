use async_trait::async_trait;
use serde_json::Value;

pub struct PluginContext {
    // Phase 2+: dispatcher branches, shared state
}

pub struct ToolContext {
    pub chat_id: i64,
    pub user_id: i64,
}

#[async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &'static str;

    fn priority(&self) -> i32 {
        0
    }

    fn requires_agent(&self) -> bool {
        false
    }

    async fn register(
        &self,
        _ctx: &mut PluginContext,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;
}

#[async_trait]
pub trait AgentTool: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn parameters_schema(&self) -> Value;

    async fn execute(
        &self,
        ctx: ToolContext,
        args: Value,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>>;
}
