use async_trait::async_trait;
use serde_json::{Value, json};

use crate::tools::{Tool, ToolContext, ToolOutput};

pub struct FileReadTool;

#[async_trait]
impl Tool for FileReadTool {
    fn name(&self) -> &str {
        "file_read"
    }

    fn description(&self) -> &str {
        "Read the UTF-8 contents of a file inside the workspace."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Relative or absolute path inside the workspace"
                }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let Some(raw_path) = args.get("path").and_then(Value::as_str) else {
            return ToolOutput::err("Missing required string parameter 'path'");
        };
        let safe_path = match ctx.workspace.validate_path(raw_path) {
            Ok(p) => p,
            Err(err) => return ToolOutput::err(err.to_string()),
        };

        match tokio::fs::read_to_string(&safe_path).await {
            Ok(content) => ToolOutput::ok(content),
            Err(err) => {
                ToolOutput::err(format!("Failed to read '{}': {}", safe_path.display(), err))
            }
        }
    }
}

pub struct FileWriteTool;

#[async_trait]
impl Tool for FileWriteTool {
    fn name(&self) -> &str {
        "file_write"
    }

    fn description(&self) -> &str {
        "Write UTF-8 text to a file inside the workspace (creates parent directories if needed)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Relative or absolute path inside the workspace"
                },
                "content": {
                    "type": "string",
                    "description": "Text content to write"
                }
            },
            "required": ["path", "content"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let Some(raw_path) = args.get("path").and_then(Value::as_str) else {
            return ToolOutput::err("Missing required string parameter 'path'");
        };
        let Some(content) = args.get("content").and_then(Value::as_str) else {
            return ToolOutput::err("Missing required string parameter 'content'");
        };
        let safe_path = match ctx.workspace.validate_path(raw_path) {
            Ok(p) => p,
            Err(err) => return ToolOutput::err(err.to_string()),
        };

        if let Some(parent) = safe_path.parent() {
            if let Err(err) = tokio::fs::create_dir_all(parent).await {
                return ToolOutput::err(format!("Failed to create directory: {err}"));
            }
        }

        match tokio::fs::write(&safe_path, content).await {
            Ok(()) => ToolOutput::ok(format!(
                "Wrote {} bytes to {}",
                content.len(),
                safe_path.display()
            )),
            Err(err) => ToolOutput::err(format!(
                "Failed to write '{}': {}",
                safe_path.display(),
                err
            )),
        }
    }
}

pub struct FileListTool;

#[async_trait]
impl Tool for FileListTool {
    fn name(&self) -> &str {
        "file_list"
    }

    fn description(&self) -> &str {
        "List files and subdirectories in a workspace directory."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Directory path (defaults to workspace root)"
                }
            },
            "required": []
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let raw_path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let safe_path = match ctx.workspace.validate_path(raw_path) {
            Ok(p) => p,
            Err(err) => return ToolOutput::err(err.to_string()),
        };

        let mut dir = match tokio::fs::read_dir(&safe_path).await {
            Ok(d) => d,
            Err(err) => {
                return ToolOutput::err(format!(
                    "Failed to list '{}': {}",
                    safe_path.display(),
                    err
                ));
            }
        };

        let mut entries = Vec::new();
        while let Ok(Some(entry)) = dir.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_string();
            let is_dir = entry
                .file_type()
                .await
                .map(|ft| ft.is_dir())
                .unwrap_or(false);
            entries.push(if is_dir { format!("{name}/") } else { name });
        }
        entries.sort();

        if entries.is_empty() {
            ToolOutput::ok("(empty directory)")
        } else {
            ToolOutput::ok(entries.join("\n"))
        }
    }
}
