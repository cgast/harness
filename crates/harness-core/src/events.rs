use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::{RwLock, broadcast};

use crate::provider::TokenUsage;
use crate::tools::ToolOutput;

/// Observable lifecycle events emitted by the agent loop.
/// Streamed live to CLI, WebSocket/Web-UI clients, and SQLite audit logs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    AgentStart {
        session_id: String,
        task: String,
        profile: String,
        model: String,
        soul: Option<String>,
    },
    IterationStart {
        session_id: String,
        iteration: usize,
    },
    ContextCompacted {
        session_id: String,
        dropped_messages: usize,
        estimated_tokens: usize,
    },
    LlmDelta {
        session_id: String,
        text: String,
    },
    ThinkingDelta {
        session_id: String,
        text: String,
    },
    LlmResponse {
        session_id: String,
        usage: TokenUsage,
        tool_call_count: usize,
    },
    ToolStart {
        session_id: String,
        call_id: String,
        name: String,
        args: serde_json::Value,
    },
    ToolResult {
        session_id: String,
        call_id: String,
        name: String,
        success: bool,
        duration_ms: u64,
        output_preview: String,
    },
    ToolBlocked {
        session_id: String,
        call_id: String,
        name: String,
        reason: String,
    },
    AgentEnd {
        session_id: String,
        success: bool,
        iterations: usize,
        usage: TokenUsage,
        aborted: bool,
    },
    Error {
        session_id: String,
        message: String,
    },
}

/// Decision returned by a `ToolHook` before a tool executes.
#[derive(Debug, Clone)]
pub enum ToolHookDecision {
    /// Proceed with the (optionally modified) arguments.
    Allow(serde_json::Value),
    /// Block execution and report the reason back to the LLM.
    Block(String),
    /// Short-circuit host execution and supply a synthetic tool result
    /// (e.g. from a Docker/bwrap sandbox interceptor — guarantees the host tool NEVER runs).
    Override(ToolOutput),
}

/// Hook invoked before a tool runs. Runs in ascending `priority()` order.
#[async_trait]
pub trait ToolHook: Send + Sync {
    fn name(&self) -> &str;
    fn priority(&self) -> i32 {
        100
    }
    async fn before_tool(&self, tool_name: &str, args: serde_json::Value) -> ToolHookDecision;
}

/// Hook invoked to append or transform the system prompt before each LLM call.
#[async_trait]
pub trait PromptHook: Send + Sync {
    fn name(&self) -> &str;
    fn priority(&self) -> i32 {
        100
    }
    async fn transform_system_prompt(&self, system_prompt: String) -> String;
}

/// Typed, lock-light event bus + ordered hook pipeline.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<AgentEvent>,
    tool_hooks: Arc<RwLock<Vec<Arc<dyn ToolHook>>>>,
    prompt_hooks: Arc<RwLock<Vec<Arc<dyn PromptHook>>>>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(512)
    }
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        Self {
            tx,
            tool_hooks: Arc::new(RwLock::new(Vec::new())),
            prompt_hooks: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// Subscribe to all live observable events.
    pub fn subscribe(&self) -> broadcast::Receiver<AgentEvent> {
        self.tx.subscribe()
    }

    /// Emit an observable event (non-blocking; drops if no subscribers are listening).
    pub fn emit(&self, event: AgentEvent) {
        let _ = self.tx.send(event);
    }

    /// Register a tool lifecycle hook (sorted by ascending priority).
    pub async fn add_tool_hook(&self, hook: Arc<dyn ToolHook>) {
        let mut hooks = self.tool_hooks.write().await;
        hooks.push(hook);
        hooks.sort_by_key(|h| h.priority());
    }

    /// Register a prompt transformation hook (sorted by ascending priority).
    pub async fn add_prompt_hook(&self, hook: Arc<dyn PromptHook>) {
        let mut hooks = self.prompt_hooks.write().await;
        hooks.push(hook);
        hooks.sort_by_key(|h| h.priority());
    }

    /// Run all registered `ToolHook`s in priority order.
    pub async fn run_tool_hooks(
        &self,
        tool_name: &str,
        mut args: serde_json::Value,
    ) -> ToolHookDecision {
        let hooks = self.tool_hooks.read().await.clone();
        for hook in hooks {
            match hook.before_tool(tool_name, args).await {
                ToolHookDecision::Allow(next_args) => args = next_args,
                ToolHookDecision::Block(reason) => return ToolHookDecision::Block(reason),
                ToolHookDecision::Override(output) => return ToolHookDecision::Override(output),
            }
        }
        ToolHookDecision::Allow(args)
    }

    /// Run all registered `PromptHook`s in priority order.
    pub async fn run_prompt_hooks(&self, mut system_prompt: String) -> String {
        let hooks = self.prompt_hooks.read().await.clone();
        for hook in hooks {
            system_prompt = hook.transform_system_prompt(system_prompt).await;
        }
        system_prompt
    }
}
