pub mod anthropic;
pub mod openai;

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::Stream;
use serde::{Deserialize, Serialize};

use crate::config::{ModelProfile, ProviderKind};
use crate::error::{HarnessError, Result};

pub use anthropic::AnthropicProvider;
pub use openai::OpenAiCompatProvider;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl Message {
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            thinking: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
        }
    }

    pub fn assistant(
        content: impl Into<String>,
        thinking: Option<String>,
        tool_calls: Vec<ToolCall>,
    ) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            thinking,
            tool_calls,
            tool_call_id: None,
            name: None,
        }
    }

    pub fn tool_result(
        tool_call_id: impl Into<String>,
        name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            thinking: None,
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
            name: Some(name.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl TokenUsage {
    pub fn add(&mut self, other: &TokenUsage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
    }

    pub fn total(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub model: String,
    pub system_prompt: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSchema>,
    pub temperature: Option<f32>,
    pub max_tokens: u32,
    pub prompt_caching: bool,
    pub thinking_budget: Option<u32>,
}

#[derive(Debug, Clone)]
pub enum StreamChunk {
    TextDelta(String),
    ThinkingDelta(String),
    ToolCall(ToolCall),
    Done(TokenUsage),
}

pub type ChatStream = Pin<Box<dyn Stream<Item = Result<StreamChunk>> + Send>>;

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn id(&self) -> &str;
    async fn chat(&self, request: ChatRequest) -> Result<ChatStream>;
}

/// Construct an `LlmProvider` from a `ModelProfile`.
pub fn provider_from_profile(profile: &ModelProfile) -> Result<Arc<dyn LlmProvider>> {
    match profile.kind {
        ProviderKind::OpenaiCompat => Ok(Arc::new(OpenAiCompatProvider::new(
            profile.base_url.clone(),
            profile.api_key.clone(),
        )?)),
        ProviderKind::Anthropic => {
            let api_key = profile.api_key.clone().ok_or_else(|| {
                HarnessError::Config(
                    "Anthropic profile requires an API key (set ANTHROPIC_API_KEY)".to_string(),
                )
            })?;
            Ok(Arc::new(AnthropicProvider::new(
                profile.base_url.clone(),
                api_key,
            )?))
        }
    }
}

/// Send an HTTP request with bounded exponential backoff on transient failures (429, 5xx).
pub(crate) async fn send_with_retry<F, Fut>(
    provider_name: &str,
    mut make_req: F,
) -> Result<reqwest::Response>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<reqwest::Response, reqwest::Error>>,
{
    const MAX_ATTEMPTS: usize = 3;
    let mut backoff = Duration::from_millis(600);

    for attempt in 1..=MAX_ATTEMPTS {
        match make_req().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    return Ok(resp);
                }
                let retryable = matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504 | 529);
                let body = resp.text().await.unwrap_or_default();
                if retryable && attempt < MAX_ATTEMPTS {
                    tracing::warn!(
                        provider = provider_name,
                        status = status.as_u16(),
                        attempt,
                        "Transient LLM error, backing off before retry"
                    );
                    tokio::time::sleep(backoff).await;
                    backoff *= 2;
                    continue;
                }
                return Err(HarnessError::Provider {
                    provider: provider_name.to_string(),
                    message: format!("HTTP {}: {}", status.as_u16(), body),
                });
            }
            Err(err) => {
                if (err.is_connect() || err.is_timeout()) && attempt < MAX_ATTEMPTS {
                    tracing::warn!(
                        provider = provider_name,
                        attempt,
                        error = %err,
                        "Transient transport error, retrying"
                    );
                    tokio::time::sleep(backoff).await;
                    backoff *= 2;
                    continue;
                }
                return Err(HarnessError::Http(err));
            }
        }
    }

    unreachable!("retry loop always returns on final attempt")
}
