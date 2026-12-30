use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::tools::{Tool, ToolContext, ToolOutput};

/// Shell command execution tool with WorkspaceGuard workdir validation and
/// clean environment isolation by default (prevents leaking API keys to child processes).
pub struct ShellTool {
    inherit_env: bool,
}

impl ShellTool {
    pub fn new(inherit_env: bool) -> Self {
        Self { inherit_env }
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn name(&self) -> &str {
        "shell"
    }

    fn description(&self) -> &str {
        "Execute a shell command inside the workspace and return stdout/stderr."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "Shell command to run"
                },
                "workdir": {
                    "type": "string",
                    "description": "Optional working directory inside the workspace"
                }
            },
            "required": ["command"]
        })
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let Some(command) = args.get("command").and_then(Value::as_str) else {
            return ToolOutput::err("Missing required string parameter 'command'");
        };
        let requested_workdir = args.get("workdir").and_then(Value::as_str);
        let safe_workdir = match ctx.workspace.validate_shell_workdir(requested_workdir) {
            Ok(p) => p,
            Err(err) => return ToolOutput::err(err.to_string()),
        };

        let mut cmd = if cfg!(target_os = "windows") {
            let mut c = Command::new("cmd");
            c.args(["/C", command]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", command]);
            c
        };

        cmd.current_dir(&safe_workdir);
        cmd.kill_on_drop(true);

        // Minimal clean environment by default so ANTHROPIC_API_KEY / OPENAI_API_KEY are not exposed
        if !self.inherit_env {
            cmd.env_clear();
            for key in ["PATH", "HOME", "USER", "LANG", "LC_ALL", "TERM", "TMPDIR"] {
                if let Ok(val) = std::env::var(key) {
                    cmd.env(key, val);
                }
            }
        }

        match cmd.output().await {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                if output.status.success() {
                    let combined = if stderr.trim().is_empty() {
                        stdout.trim().to_string()
                    } else if stdout.trim().is_empty() {
                        format!("STDERR:\n{}", stderr.trim())
                    } else {
                        format!("{}\nSTDERR:\n{}", stdout.trim(), stderr.trim())
                    };
                    ToolOutput::ok(if combined.is_empty() {
                        "(no output)".to_string()
                    } else {
                        combined
                    })
                } else {
                    let code = output.status.code().unwrap_or(-1);
                    ToolOutput::err(
                        format!("Exit code: {code}\n{}\n{}", stderr.trim(), stdout.trim())
                            .trim()
                            .to_string(),
                    )
                }
            }
            Err(err) => ToolOutput::err(format!("Failed to execute command: {err}")),
        }
    }
}
