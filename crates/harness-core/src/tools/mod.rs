pub mod file_ops;
pub mod http;
pub mod memory;
pub mod shell;
pub mod skill;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::persistence::SqliteStore;
use crate::provider::ToolSchema;
use crate::workspace::WorkspaceGuard;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOutput {
    pub success: bool,
    pub output: String,
}

impl ToolOutput {
    pub fn ok(output: impl Into<String>) -> Self {
        Self {
            success: true,
            output: output.into(),
        }
    }

    pub fn err(output: impl Into<String>) -> Self {
        Self {
            success: false,
            output: output.into(),
        }
    }
}

/// Execution context supplied to every tool invocation.
#[derive(Clone)]
pub struct ToolContext {
    pub workspace: Arc<WorkspaceGuard>,
    pub store: Option<Arc<SqliteStore>>,
    pub max_output_chars: usize,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters(&self) -> Value;
    fn timeout(&self) -> Duration {
        Duration::from_secs(30)
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput;
}

/// Deterministic, thread-safe registry of tools (BTreeMap ensures stable tool ordering
/// for KV-cache and Anthropic prompt-cache hits).
#[derive(Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.tools
            .values()
            .map(|t| ToolSchema {
                name: t.name().to_string(),
                description: t.description().to_string(),
                parameters: t.parameters(),
            })
            .collect()
    }
}
