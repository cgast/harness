use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{HarnessError, Result};
use crate::workspace::WorkspacePermissions;

/// Top-level Harness configuration loaded from `~/.harness/config.yaml` (or `$HARNESS_HOME/config.yaml`).
///
/// Designed local-first: switching from a cloud model to a local inference server
/// (`llama-server`, `mlx-lm`, Ollama, vLLM) is a single profile change.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HarnessConfig {
    /// Named model profiles (e.g. `default`, `local`, `fast`, `claude`).
    pub profiles: HashMap<String, ModelProfile>,

    /// Default runtime settings.
    pub defaults: RuntimeDefaults,

    /// Workspace access boundaries enforced by `WorkspaceGuard`.
    pub workspace: WorkspacePermissions,

    /// MCP (Model Context Protocol) servers attached to the runtime.
    pub mcp_servers: HashMap<String, McpServerConfig>,

    /// Daemon server settings (`harness daemon`).
    pub daemon: DaemonConfig,

    /// Resolved Harness home directory (not serialized unless set).
    #[serde(skip)]
    pub harness_home: PathBuf,

    /// Active workspace directory for tool execution.
    #[serde(skip)]
    pub workdir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// OpenAI-compatible Chat Completions API (works with `llama-server`, `mlx-lm`, Ollama, vLLM, LM Studio, OpenAI).
    OpenaiCompat,
    /// Anthropic Messages API (Claude models with prompt caching and extended thinking).
    Anthropic,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelProfile {
    pub kind: ProviderKind,
    /// Base URL for the API endpoint (e.g. `http://127.0.0.1:11434/v1`, `http://127.0.0.1:8080/v1`, `https://api.anthropic.com`).
    pub base_url: String,
    /// Model identifier passed to the server.
    pub model: String,
    /// Optional API key; supports `${ENV_VAR}` interpolation. Omit or leave empty for local servers.
    #[serde(default)]
    pub api_key: Option<String>,
    /// Context window token budget used for prefix-stable compaction.
    #[serde(default = "default_context_window")]
    pub context_window: usize,
    /// Default max output tokens per turn.
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// Sampling temperature.
    #[serde(default)]
    pub temperature: Option<f32>,
    /// Enable Anthropic prompt caching (`cache_control: ephemeral`) when supported.
    #[serde(default = "default_true")]
    pub prompt_caching: bool,
    /// Optional thinking token budget for Anthropic extended thinking.
    #[serde(default)]
    pub thinking_budget: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeDefaults {
    /// Active profile name from `profiles`.
    pub profile: String,
    /// Default soul ID from `souls/`.
    pub soul: String,
    /// Maximum agentic loop iterations per task.
    pub max_iterations: usize,
    /// Maximum characters preserved per tool result before truncation.
    pub max_tool_output_chars: usize,
    /// Whether `shell` inherits host environment variables (`false` = minimal clean env for secret safety).
    pub shell_inherit_env: bool,
    /// Allow `http_fetch` to reach loopback/private networks (disabled by default to prevent SSRF).
    pub allow_private_http: bool,
    /// Run tool calls emitted in the same turn concurrently.
    pub parallel_tool_calls: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Executable to spawn over stdio (e.g. `npx`, `uvx`, `python3`, `/path/to/mcp-server`).
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    /// Bind address — defaults strictly to loopback (`127.0.0.1`) for safety.
    pub bind: String,
    pub port: u16,
    /// Optional static Bearer token (supports `${ENV_VAR}`). If unset, an ephemeral random token is generated on startup.
    pub auth_token: Option<String>,
    /// Allowed CORS origins. Empty = same-origin only (no wildcard `*`).
    pub allowed_origins: Vec<String>,
    /// Max HTTP request body size in bytes.
    pub max_body_bytes: usize,
}

fn default_context_window() -> usize {
    128_000
}

fn default_max_tokens() -> u32 {
    8192
}

fn default_true() -> bool {
    true
}

impl Default for RuntimeDefaults {
    fn default() -> Self {
        Self {
            profile: "auto".to_string(),
            soul: "default".to_string(),
            max_iterations: 25,
            max_tool_output_chars: 32_000,
            shell_inherit_env: false,
            allow_private_http: false,
            parallel_tool_calls: true,
        }
    }
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1".to_string(),
            port: 3737,
            auth_token: None,
            allowed_origins: Vec::new(),
            max_body_bytes: 2 * 1024 * 1024, // 2 MiB
        }
    }
}

impl Default for HarnessConfig {
    fn default() -> Self {
        let mut profiles = HashMap::new();

        // Local-first profiles ready for llama.cpp, MLX, and Ollama out of the box
        profiles.insert(
            "ollama".to_string(),
            ModelProfile {
                kind: ProviderKind::OpenaiCompat,
                base_url: "http://127.0.0.1:11434/v1".to_string(),
                model: "qwen3:14b".to_string(),
                api_key: None,
                context_window: 32_768,
                max_tokens: 4096,
                temperature: Some(0.6),
                prompt_caching: false,
                thinking_budget: None,
            },
        );
        profiles.insert(
            "local".to_string(),
            ModelProfile {
                kind: ProviderKind::OpenaiCompat,
                base_url: "http://127.0.0.1:8080/v1".to_string(),
                model: "local-model".to_string(),
                api_key: None,
                context_window: 32_768,
                max_tokens: 4096,
                temperature: Some(0.6),
                prompt_caching: false,
                thinking_budget: None,
            },
        );
        profiles.insert(
            "anthropic".to_string(),
            ModelProfile {
                kind: ProviderKind::Anthropic,
                base_url: "https://api.anthropic.com".to_string(),
                model: "claude-sonnet-4-5".to_string(),
                api_key: Some("${ANTHROPIC_API_KEY}".to_string()),
                context_window: 200_000,
                max_tokens: 8192,
                temperature: Some(0.7),
                prompt_caching: true,
                thinking_budget: None,
            },
        );
        profiles.insert(
            "openai".to_string(),
            ModelProfile {
                kind: ProviderKind::OpenaiCompat,
                base_url: "https://api.openai.com/v1".to_string(),
                model: "gpt-5".to_string(),
                api_key: Some("${OPENAI_API_KEY}".to_string()),
                context_window: 200_000,
                max_tokens: 8192,
                temperature: Some(0.7),
                prompt_caching: false,
                thinking_budget: None,
            },
        );

        Self {
            profiles,
            defaults: RuntimeDefaults::default(),
            workspace: WorkspacePermissions::default(),
            mcp_servers: HashMap::new(),
            daemon: DaemonConfig::default(),
            harness_home: resolve_harness_home(),
            workdir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        }
    }
}

impl HarnessConfig {
    /// Load configuration from an explicit path or `$HARNESS_HOME/config.yaml`.
    /// Falls back cleanly to defaults if no config file exists yet.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let home = resolve_harness_home();
        let config_path = path
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("config.yaml"));

        let mut cfg = if config_path.exists() {
            let raw = std::fs::read_to_string(&config_path)?;
            let mut parsed: HarnessConfig = serde_yaml_ng::from_str(&raw)?;
            // Merge built-in fallback profiles if user only configured a subset
            for (k, v) in HarnessConfig::default().profiles {
                parsed.profiles.entry(k).or_insert(v);
            }
            parsed
        } else {
            HarnessConfig::default()
        };

        cfg.harness_home = home;
        cfg.workdir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

        // Resolve `${ENV_VAR}` placeholders in API keys and daemon token
        for profile in cfg.profiles.values_mut() {
            if let Some(ref key) = profile.api_key {
                let resolved = resolve_env_vars(key);
                profile.api_key = if resolved.is_empty() {
                    None
                } else {
                    Some(resolved)
                };
            }
        }
        if let Some(ref token) = cfg.daemon.auth_token {
            let resolved = resolve_env_vars(token);
            cfg.daemon.auth_token = if resolved.is_empty() {
                None
            } else {
                Some(resolved)
            };
        }
        for srv in cfg.mcp_servers.values_mut() {
            for val in srv.env.values_mut() {
                *val = resolve_env_vars(val);
            }
        }

        Ok(cfg)
    }

    /// Resolve the active model profile.
    /// When `profile_override` or `defaults.profile` is `"auto"`, selects in priority:
    /// `ANTHROPIC_API_KEY` -> `OPENAI_API_KEY` -> `ollama` (local).
    pub fn resolve_profile(
        &self,
        profile_override: Option<&str>,
    ) -> Result<(String, ModelProfile)> {
        let name = profile_override
            .map(str::to_string)
            .unwrap_or_else(|| self.defaults.profile.clone());

        let selected = if name == "auto" {
            if self
                .profiles
                .get("anthropic")
                .and_then(|p| p.api_key.as_ref())
                .is_some()
            {
                "anthropic".to_string()
            } else if self
                .profiles
                .get("openai")
                .and_then(|p| p.api_key.as_ref())
                .is_some()
            {
                "openai".to_string()
            } else {
                "ollama".to_string()
            }
        } else {
            name
        };

        let profile = self.profiles.get(&selected).cloned().ok_or_else(|| {
            let available: Vec<_> = self.profiles.keys().cloned().collect();
            HarnessError::Config(format!(
                "Unknown profile '{}'. Available: {}",
                selected,
                available.join(", ")
            ))
        })?;

        Ok((selected, profile))
    }

    /// Candidate directories searched for `souls/*.yaml`.
    pub fn soul_dirs(&self) -> Vec<PathBuf> {
        vec![self.harness_home.join("souls"), self.workdir.join("souls")]
    }

    /// Candidate directories searched for `skills/*/SKILL.md`.
    pub fn skill_dirs(&self) -> Vec<PathBuf> {
        vec![
            self.harness_home.join("skills"),
            self.workdir.join("skills"),
        ]
    }
}

pub fn resolve_harness_home() -> PathBuf {
    if let Ok(home) = std::env::var("HARNESS_HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".harness");
    }
    PathBuf::from(".harness")
}

/// Replace `${VAR_NAME}` tokens with environment variable values (empty string if unset).
pub fn resolve_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '$' && chars.peek() == Some(&'{') {
            chars.next(); // consume '{'
            let mut var_name = String::new();
            let mut closed = false;
            for c in chars.by_ref() {
                if c == '}' {
                    closed = true;
                    break;
                }
                var_name.push(c);
            }
            if closed && !var_name.is_empty() {
                if let Ok(val) = std::env::var(&var_name) {
                    out.push_str(&val);
                }
            } else {
                out.push_str("${");
                out.push_str(&var_name);
            }
        } else {
            out.push(ch);
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_var_resolution_replaces_known_and_drops_unknown() {
        // SAFETY: isolated test variable name
        unsafe {
            std::env::set_var("HARNESS_TEST_KEY_123", "secret-val");
        }
        assert_eq!(
            resolve_env_vars("prefix-${HARNESS_TEST_KEY_123}-suffix"),
            "prefix-secret-val-suffix"
        );
        assert_eq!(resolve_env_vars("${HARNESS_UNSET_VAR_999}"), "");
        unsafe {
            std::env::remove_var("HARNESS_TEST_KEY_123");
        }
    }

    #[test]
    fn default_config_includes_local_profiles() {
        let cfg = HarnessConfig::default();
        assert!(cfg.profiles.contains_key("ollama"));
        assert!(cfg.profiles.contains_key("local"));
        assert_eq!(cfg.daemon.bind, "127.0.0.1");
        assert!(!cfg.defaults.allow_private_http);
        assert!(!cfg.defaults.shell_inherit_env);
    }
}
