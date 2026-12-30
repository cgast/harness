use async_trait::async_trait;
use serde_json::{Value, json};

use crate::tools::{Tool, ToolContext, ToolOutput};

/// Save a persistent personal fact or note into the local SQLite FTS5 memory store.
pub struct MemorySaveTool;

#[async_trait]
impl Tool for MemorySaveTool {
    fn name(&self) -> &str {
        "memory_save"
    }

    fn description(&self) -> &str {
        "Store or update a persistent fact in your local offline memory (searchable across sessions)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "Short unique key (e.g. 'user_os', 'project_notes')"
                },
                "value": {
                    "type": "string",
                    "description": "Fact or note to remember"
                },
                "scope": {
                    "type": "string",
                    "description": "Optional namespace (defaults to 'global')"
                }
            },
            "required": ["key", "value"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let Some(store) = &ctx.store else {
            return ToolOutput::err("Persistence store is not configured.");
        };
        let Some(key) = args.get("key").and_then(Value::as_str) else {
            return ToolOutput::err("Missing required string parameter 'key'");
        };
        let Some(value) = args.get("value").and_then(Value::as_str) else {
            return ToolOutput::err("Missing required string parameter 'value'");
        };
        let scope = args
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("global");

        match store.set_memory(key, value, scope) {
            Ok(()) => ToolOutput::ok(format!("Saved memory '{key}' (scope: {scope}).")),
            Err(err) => ToolOutput::err(format!("Failed to save memory: {err}")),
        }
    }
}

/// Full-text search across saved local memories using SQLite FTS5.
pub struct MemorySearchTool;

#[async_trait]
impl Tool for MemorySearchTool {
    fn name(&self) -> &str {
        "memory_search"
    }

    fn description(&self) -> &str {
        "Search saved local memories by keyword (FTS5 full-text search) or list recent memories when query is empty."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Keywords to search for (leave empty to list recent memories)"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum results to return (default: 10)"
                }
            },
            "required": []
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let Some(store) = &ctx.store else {
            return ToolOutput::err("Persistence store is not configured.");
        };
        let query = args.get("query").and_then(Value::as_str).unwrap_or("");
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;

        match store.search_memory(query, limit) {
            Ok(records) if records.is_empty() => ToolOutput::ok("No matching memories found."),
            Ok(records) => {
                let lines: Vec<String> = records
                    .into_iter()
                    .map(|r| format!("- [{}] {}: {}", r.scope, r.key, r.value))
                    .collect();
                ToolOutput::ok(lines.join("\n"))
            }
            Err(err) => ToolOutput::err(format!("Memory search failed: {err}")),
        }
    }
}
