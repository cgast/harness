use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::provider::{Message, TokenUsage};

/// Per-session mutable agent state (never shared across concurrent sessions).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentState {
    pub session_id: String,
    pub task: String,
    pub profile: String,
    pub model: String,
    pub soul_id: Option<String>,
    pub iteration: usize,
    pub messages: Vec<Message>,
    pub usage: TokenUsage,
    pub started_at: DateTime<Utc>,
}

impl AgentState {
    pub fn new(
        task: impl Into<String>,
        profile: impl Into<String>,
        model: impl Into<String>,
        soul_id: Option<String>,
    ) -> Self {
        Self {
            session_id: Uuid::new_v4().to_string(),
            task: task.into(),
            profile: profile.into(),
            model: model.into(),
            soul_id,
            iteration: 0,
            messages: Vec::new(),
            usage: TokenUsage::default(),
            started_at: Utc::now(),
        }
    }
}

/// Final outcome of a single `run_loop` execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopResult {
    pub session_id: String,
    pub success: bool,
    pub response: String,
    pub thinking: Option<String>,
    pub iterations: usize,
    pub usage: TokenUsage,
    pub aborted: bool,
}
