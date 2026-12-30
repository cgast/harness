use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::config::McpServerConfig;
use crate::error::{HarnessError, Result};
use crate::tools::{Tool, ToolContext, ToolOutput};

/// Minimal, zero-extra-dependency Model Context Protocol (MCP) stdio client
/// implementing JSON-RPC 2.0 (`initialize`, `notifications/initialized`,
/// `tools/list`, and `tools/call`).
///
/// Process-isolated by design: each MCP server runs in its own child process
/// rather than inside the Harness core process.
pub struct McpClient {
    server_name: String,
    io: Mutex<McpProcessIo>,
    next_id: AtomicU64,
}

struct McpProcessIo {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

#[derive(Debug, Clone)]
pub struct McpToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

impl McpClient {
    /// Spawn a configured stdio MCP server and perform the MCP handshake.
    pub async fn connect(server_name: &str, cfg: &McpServerConfig) -> Result<Arc<Self>> {
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        for (k, v) in &cfg.env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|e| HarnessError::Mcp {
            server: server_name.to_string(),
            message: format!("failed to spawn '{}': {e}", cfg.command),
        })?;

        let stdin = child.stdin.take().ok_or_else(|| HarnessError::Mcp {
            server: server_name.to_string(),
            message: "failed to capture child stdin".to_string(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| HarnessError::Mcp {
            server: server_name.to_string(),
            message: "failed to capture child stdout".to_string(),
        })?;

        let client = Arc::new(Self {
            server_name: server_name.to_string(),
            io: Mutex::new(McpProcessIo {
                _child: child,
                stdin,
                stdout: BufReader::new(stdout),
            }),
            next_id: AtomicU64::new(1),
        });

        // MCP handshake: `initialize` request + `notifications/initialized`
        let _init_resp = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {
                        "name": "harness",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )
            .await?;

        client
            .notify("notifications/initialized", json!({}))
            .await?;

        Ok(client)
    }

    /// Discover all tools exposed by this MCP server via `tools/list`.
    pub async fn list_tools(&self) -> Result<Vec<McpToolInfo>> {
        let result = self.request("tools/list", json!({})).await?;
        let mut out = Vec::new();

        if let Some(tools) = result.get("tools").and_then(Value::as_array) {
            for t in tools {
                let Some(name) = t.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let description = t
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let input_schema = t
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                out.push(McpToolInfo {
                    name: name.to_string(),
                    description,
                    input_schema,
                });
            }
        }

        Ok(out)
    }

    /// Invoke a remote MCP tool via `tools/call`.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<ToolOutput> {
        let result = self
            .request(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": arguments,
                }),
            )
            .await?;

        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let text = if let Some(items) = result.get("content").and_then(Value::as_array) {
            items
                .iter()
                .filter_map(|item| {
                    item.get("text")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| Some(item.to_string()))
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            result.to_string()
        };

        Ok(ToolOutput {
            success: !is_error,
            output: if text.is_empty() {
                "(no output)".to_string()
            } else {
                text
            },
        })
    }

    /// Wrap all tools from this MCP server into `Tool` trait objects suitable for `ToolRegistry`.
    pub async fn into_tools(self: Arc<Self>) -> Result<Vec<Arc<dyn Tool>>> {
        let infos = self.list_tools().await?;
        let tools = infos
            .into_iter()
            .map(|info| {
                let namespaced = format!("mcp__{}__{}", self.server_name, info.name);
                Arc::new(McpProxiedTool {
                    registered_name: namespaced,
                    remote_name: info.name,
                    description: info.description,
                    parameters: info.input_schema,
                    client: Arc::clone(&self),
                }) as Arc<dyn Tool>
            })
            .collect();
        Ok(tools)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let mut io = self.io.lock().await;
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');
        io.stdin.write_all(line.as_bytes()).await?;
        io.stdin.flush().await?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let mut io = self.io.lock().await;
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');
        io.stdin.write_all(line.as_bytes()).await?;
        io.stdin.flush().await?;

        // Read lines until we get the matching JSON-RPC response ID (ignoring notifications)
        let mut resp_line = String::new();
        loop {
            resp_line.clear();
            let read_res =
                tokio::time::timeout(Duration::from_secs(30), io.stdout.read_line(&mut resp_line))
                    .await
                    .map_err(|_| HarnessError::Mcp {
                        server: self.server_name.clone(),
                        message: format!("timed out waiting for '{method}' response"),
                    })?;

            let bytes = read_res?;
            if bytes == 0 {
                return Err(HarnessError::Mcp {
                    server: self.server_name.clone(),
                    message: "MCP server closed stdout unexpectedly".to_string(),
                });
            }

            let Ok(msg) = serde_json::from_str::<Value>(resp_line.trim()) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = msg.get("error") {
                return Err(HarnessError::Mcp {
                    server: self.server_name.clone(),
                    message: err.to_string(),
                });
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }
}

struct McpProxiedTool {
    registered_name: String,
    remote_name: String,
    description: String,
    parameters: Value,
    client: Arc<McpClient>,
}

#[async_trait]
impl Tool for McpProxiedTool {
    fn name(&self) -> &str {
        &self.registered_name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        self.parameters.clone()
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> ToolOutput {
        match self.client.call_tool(&self.remote_name, args).await {
            Ok(out) => out,
            Err(err) => {
                ToolOutput::err(format!("MCP tool '{}' failed: {err}", self.registered_name))
            }
        }
    }
}

/// Connect all enabled MCP servers from configuration and return their wrapped tools.
pub async fn connect_configured_servers(
    servers: &HashMap<String, McpServerConfig>,
) -> Vec<Arc<dyn Tool>> {
    let mut all_tools = Vec::new();
    for (name, cfg) in servers {
        if !cfg.enabled {
            continue;
        }
        match McpClient::connect(name, cfg).await {
            Ok(client) => match client.into_tools().await {
                Ok(tools) => {
                    tracing::info!(server = %name, count = tools.len(), "Connected MCP server");
                    all_tools.extend(tools);
                }
                Err(err) => {
                    tracing::warn!(server = %name, error = %err, "Failed to list MCP tools");
                }
            },
            Err(err) => {
                tracing::warn!(server = %name, error = %err, "Failed to connect MCP server");
            }
        }
    }
    all_tools
}
