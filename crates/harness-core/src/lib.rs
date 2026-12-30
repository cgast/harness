pub mod config;
pub mod engine;
pub mod error;
pub mod events;
pub mod mcp;
pub mod persistence;
pub mod provider;
pub mod skills;
pub mod soul;
pub mod tools;
pub mod workspace;

use std::sync::Arc;

use chrono::Utc;
use tokio_util::sync::CancellationToken;

use crate::config::{HarnessConfig, ModelProfile};
use crate::engine::{AgentState, LoopConfig, LoopResult, run_loop};
use crate::error::Result;
use crate::events::EventBus;
use crate::mcp::connect_configured_servers;
use crate::persistence::{SessionRecord, SqliteStore};
use crate::provider::{LlmProvider, Message, provider_from_profile};
use crate::skills::Skill;
use crate::soul::SoulDocument;
use crate::tools::file_ops::{FileListTool, FileReadTool, FileWriteTool};
use crate::tools::http::HttpFetchTool;
use crate::tools::memory::{MemorySaveTool, MemorySearchTool};
use crate::tools::shell::ShellTool;
use crate::tools::skill::LoadSkillTool;
use crate::tools::{ToolContext, ToolRegistry};
use crate::workspace::WorkspaceGuard;

/// High-level runtime facade combining config, provider, soul, `SKILL.md` skills,
/// built-in tools, MCP servers, SQLite persistence, and the typed `EventBus`.
///
/// Safe to share across concurrent HTTP/WebSocket sessions: each `run()` creates
/// an isolated `AgentState` rather than mutating shared global state.
pub struct HarnessRuntime {
    pub config: HarnessConfig,
    pub profile_name: String,
    pub profile: ModelProfile,
    pub provider: Arc<dyn LlmProvider>,
    pub soul: Option<SoulDocument>,
    pub skills: Vec<Skill>,
    pub tools: Arc<ToolRegistry>,
    pub workspace: Arc<WorkspaceGuard>,
    pub store: Arc<SqliteStore>,
    pub bus: EventBus,
}

#[derive(Debug, Default, Clone)]
pub struct RuntimeOverrides {
    pub profile: Option<String>,
    pub model: Option<String>,
    pub soul: Option<String>,
    pub max_iterations: Option<usize>,
    pub ephemeral: bool,
}

impl HarnessRuntime {
    /// Initialize a complete Harness runtime from configuration + optional CLI overrides.
    pub async fn init(config: HarnessConfig, overrides: RuntimeOverrides) -> Result<Self> {
        let (profile_name, mut profile) = config.resolve_profile(overrides.profile.as_deref())?;
        if let Some(model) = overrides.model {
            profile.model = model;
        }
        let provider = provider_from_profile(&profile)?;

        // SQLite persistence (local file under $HARNESS_HOME/data/harness.db or in-memory)
        let store = if overrides.ephemeral {
            Arc::new(SqliteStore::open_in_memory()?)
        } else {
            let db_path = config.harness_home.join("data").join("harness.db");
            Arc::new(SqliteStore::open(&db_path)?)
        };

        let workspace = Arc::new(WorkspaceGuard::new(
            &config.workdir,
            config.workspace.clone(),
        ));

        let soul_id = overrides.soul.as_deref().unwrap_or(&config.defaults.soul);
        let soul = SoulDocument::find(soul_id, &config.soul_dirs());

        let skills = Skill::discover(&config.skill_dirs());

        // Built-in tools (deterministic BTreeMap order)
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FileReadTool));
        registry.register(Arc::new(FileWriteTool));
        registry.register(Arc::new(FileListTool));
        registry.register(Arc::new(ShellTool::new(config.defaults.shell_inherit_env)));
        registry.register(Arc::new(HttpFetchTool::new(
            config.defaults.allow_private_http,
        )));
        registry.register(Arc::new(MemorySaveTool));
        registry.register(Arc::new(MemorySearchTool));
        if !skills.is_empty() {
            registry.register(Arc::new(LoadSkillTool::new(skills.clone())));
        }

        // Attach configured stdio MCP servers (process-isolated)
        for mcp_tool in connect_configured_servers(&config.mcp_servers).await {
            registry.register(mcp_tool);
        }

        let mut cfg = config;
        if let Some(max_it) = overrides.max_iterations {
            cfg.defaults.max_iterations = max_it;
        }

        Ok(Self {
            config: cfg,
            profile_name,
            profile,
            provider,
            soul,
            skills,
            tools: Arc::new(registry),
            workspace,
            store,
            bus: EventBus::default(),
        })
    }

    /// Execute a single task (optionally continuing prior conversation messages)
    /// and persist the session transcript to SQLite.
    pub async fn run_with_history(
        &self,
        task: &str,
        prior_messages: Vec<Message>,
        cancel: CancellationToken,
    ) -> Result<(LoopResult, AgentState)> {
        let loop_cfg = LoopConfig {
            provider: Arc::clone(&self.provider),
            profile_name: self.profile_name.clone(),
            profile: self.profile.clone(),
            bus: self.bus.clone(),
            tools: Arc::clone(&self.tools),
            tool_ctx: ToolContext {
                workspace: Arc::clone(&self.workspace),
                store: Some(Arc::clone(&self.store)),
                max_output_chars: self.config.defaults.max_tool_output_chars,
            },
            soul: self.soul.clone(),
            skills: self.skills.clone(),
            max_iterations: self.config.defaults.max_iterations,
            parallel_tool_calls: self.config.defaults.parallel_tool_calls,
            cancel,
        };

        let (result, state) = run_loop(task, prior_messages, &loop_cfg).await?;

        // Persist session cleanly
        let record = SessionRecord {
            id: state.session_id.clone(),
            task: state.task.clone(),
            profile: state.profile.clone(),
            model: state.model.clone(),
            soul_id: state.soul_id.clone(),
            messages_json: serde_json::to_string(&state.messages)?,
            usage_json: serde_json::to_string(&state.usage)?,
            created_at: state.started_at.to_rfc3339(),
            ended_at: Some(Utc::now().to_rfc3339()),
        };
        if let Err(err) = self.store.save_session(&record) {
            tracing::warn!(error = %err, "Failed to persist session record");
        }

        Ok((result, state))
    }

    /// Convenience wrapper for single-shot tasks.
    pub async fn run(
        &self,
        task: &str,
        cancel: CancellationToken,
    ) -> Result<(LoopResult, AgentState)> {
        self.run_with_history(task, Vec::new(), cancel).await
    }
}
