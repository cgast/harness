use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Value, json};

use crate::error::{HarnessError, Result};
use crate::provider::{
    ChatRequest, ChatStream, LlmProvider, Role, StreamChunk, TokenUsage, ToolCall, send_with_retry,
};

/// Anthropic Messages API provider.
///
/// Features:
/// - Properly groups consecutive `Role::Tool` results into a single `user` turn
///   (required by the Anthropic Messages API for parallel tool calls).
/// - Ephemeral prompt caching on system prompt and tool definitions (`cache_control`).
/// - Streaming support for `text_delta`, `thinking_delta`, and `input_json_delta`.
pub struct AnthropicProvider {
    base_url: String,
    api_key: String,
    client: reqwest::Client,
}

impl AnthropicProvider {
    pub fn new(base_url: String, api_key: String) -> Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            client,
        })
    }

    pub(crate) fn build_body(&self, req: &ChatRequest) -> Value {
        let mut messages: Vec<Value> = Vec::new();
        let mut pending_tool_results: Vec<Value> = Vec::new();

        let flush_tool_results = |pending: &mut Vec<Value>, msgs: &mut Vec<Value>| {
            if !pending.is_empty() {
                msgs.push(json!({
                    "role": "user",
                    "content": std::mem::take(pending),
                }));
            }
        };

        for msg in &req.messages {
            if msg.role == Role::Tool {
                pending_tool_results.push(json!({
                    "type": "tool_result",
                    "tool_use_id": msg.tool_call_id.as_deref().unwrap_or(""),
                    "content": msg.content,
                }));
                continue;
            }

            // Flush any accumulated tool results into ONE user message before the next non-tool turn
            flush_tool_results(&mut pending_tool_results, &mut messages);

            match msg.role {
                Role::System => {} // handled via top-level `system`
                Role::User => {
                    messages.push(json!({
                        "role": "user",
                        "content": msg.content,
                    }));
                }
                Role::Assistant => {
                    if msg.tool_calls.is_empty() {
                        messages.push(json!({
                            "role": "assistant",
                            "content": msg.content,
                        }));
                    } else {
                        let mut blocks = Vec::new();
                        if !msg.content.is_empty() {
                            blocks.push(json!({ "type": "text", "text": msg.content }));
                        }
                        for tc in &msg.tool_calls {
                            blocks.push(json!({
                                "type": "tool_use",
                                "id": tc.id,
                                "name": tc.name,
                                "input": tc.arguments,
                            }));
                        }
                        messages.push(json!({
                            "role": "assistant",
                            "content": blocks,
                        }));
                    }
                }
                Role::Tool => unreachable!(),
            }
        }
        flush_tool_results(&mut pending_tool_results, &mut messages);

        let mut body = json!({
            "model": req.model,
            "messages": messages,
            "max_tokens": req.max_tokens,
            "stream": true,
        });

        if !req.system_prompt.is_empty() {
            if req.prompt_caching {
                body["system"] = json!([{
                    "type": "text",
                    "text": req.system_prompt,
                    "cache_control": { "type": "ephemeral" },
                }]);
            } else {
                body["system"] = Value::String(req.system_prompt.clone());
            }
        }

        if let Some(budget) = req.thinking_budget {
            body["thinking"] = json!({
                "type": "enabled",
                "budget_tokens": budget,
            });
            // Anthropic disallows explicit temperature when extended thinking is enabled
        } else if let Some(temp) = req.temperature {
            body["temperature"] = json!(temp);
        }

        if !req.tools.is_empty() {
            let last_idx = req.tools.len() - 1;
            let tools: Vec<Value> = req
                .tools
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let mut obj = json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.parameters,
                    });
                    if req.prompt_caching && i == last_idx {
                        obj["cache_control"] = json!({ "type": "ephemeral" });
                    }
                    obj
                })
                .collect();
            body["tools"] = Value::Array(tools);
        }

        body
    }
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    fn id(&self) -> &str {
        "anthropic"
    }

    async fn chat(&self, request: ChatRequest) -> Result<ChatStream> {
        let url = format!("{}/v1/messages", self.base_url);
        let body = self.build_body(&request);
        let api_key = self.api_key.clone();
        let client = self.client.clone();

        let response = send_with_retry("anthropic", || {
            client
                .post(&url)
                .header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&body)
                .send()
        })
        .await?;

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<StreamChunk>>(64);

        tokio::spawn(async move {
            let mut byte_stream = response.bytes_stream();
            let mut line_buf = String::new();
            let mut cur_tool_id = String::new();
            let mut cur_tool_name = String::new();
            let mut cur_tool_json = String::new();
            let mut usage = TokenUsage::default();

            while let Some(item) = byte_stream.next().await {
                let bytes = match item {
                    Ok(b) => b,
                    Err(err) => {
                        let _ = tx.send(Err(err.into())).await;
                        return;
                    }
                };

                line_buf.push_str(&String::from_utf8_lossy(&bytes));
                while let Some(pos) = line_buf.find('\n') {
                    let line = line_buf[..pos].trim().to_string();
                    line_buf.drain(..=pos);

                    let Some(payload) = line.strip_prefix("data: ") else {
                        continue;
                    };
                    let Ok(json) = serde_json::from_str::<Value>(payload) else {
                        continue;
                    };

                    match json.get("type").and_then(Value::as_str).unwrap_or("") {
                        "message_start" => {
                            if let Some(u) = json.pointer("/message/usage") {
                                usage.input_tokens =
                                    u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                                usage.cache_read_tokens = u
                                    .get("cache_read_input_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                                usage.cache_write_tokens = u
                                    .get("cache_creation_input_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                            }
                        }
                        "content_block_start" => {
                            if json.pointer("/content_block/type").and_then(Value::as_str)
                                == Some("tool_use")
                            {
                                cur_tool_id = json
                                    .pointer("/content_block/id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                cur_tool_name = json
                                    .pointer("/content_block/name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                cur_tool_json.clear();
                            }
                        }
                        "content_block_delta" => {
                            let delta_type = json
                                .pointer("/delta/type")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            match delta_type {
                                "text_delta" => {
                                    if let Some(text) =
                                        json.pointer("/delta/text").and_then(Value::as_str)
                                    {
                                        if tx
                                            .send(Ok(StreamChunk::TextDelta(text.to_string())))
                                            .await
                                            .is_err()
                                        {
                                            return;
                                        }
                                    }
                                }
                                "thinking_delta" => {
                                    if let Some(thinking) =
                                        json.pointer("/delta/thinking").and_then(Value::as_str)
                                    {
                                        if tx
                                            .send(Ok(StreamChunk::ThinkingDelta(
                                                thinking.to_string(),
                                            )))
                                            .await
                                            .is_err()
                                        {
                                            return;
                                        }
                                    }
                                }
                                "input_json_delta" => {
                                    if let Some(part) =
                                        json.pointer("/delta/partial_json").and_then(Value::as_str)
                                    {
                                        cur_tool_json.push_str(part);
                                    }
                                }
                                _ => {}
                            }
                        }
                        "content_block_stop" => {
                            if !cur_tool_name.is_empty() {
                                let arguments = serde_json::from_str(&cur_tool_json)
                                    .unwrap_or_else(|_| json!({}));
                                let call = ToolCall {
                                    id: std::mem::take(&mut cur_tool_id),
                                    name: std::mem::take(&mut cur_tool_name),
                                    arguments,
                                };
                                cur_tool_json.clear();
                                if tx.send(Ok(StreamChunk::ToolCall(call))).await.is_err() {
                                    return;
                                }
                            }
                        }
                        "message_delta" => {
                            if let Some(out) =
                                json.pointer("/usage/output_tokens").and_then(Value::as_u64)
                            {
                                usage.output_tokens = out;
                            }
                        }
                        "message_stop" => {
                            let _ = tx.send(Ok(StreamChunk::Done(usage.clone()))).await;
                            return;
                        }
                        "error" => {
                            let msg = json
                                .pointer("/error/message")
                                .and_then(Value::as_str)
                                .unwrap_or("Unknown Anthropic stream error")
                                .to_string();
                            let _ = tx
                                .send(Err(HarnessError::Provider {
                                    provider: "anthropic".to_string(),
                                    message: msg,
                                }))
                                .await;
                            return;
                        }
                        _ => {}
                    }
                }
            }

            let _ = tx.send(Ok(StreamChunk::Done(usage))).await;
        });

        let stream = futures_util::stream::unfold(rx, |mut rx| async {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Message;

    #[test]
    fn groups_multiple_tool_results_into_single_user_message() {
        let provider = AnthropicProvider::new(
            "https://api.anthropic.com".to_string(),
            "test-key".to_string(),
        )
        .unwrap();

        let req = ChatRequest {
            model: "claude-sonnet-4-5".to_string(),
            system_prompt: "Be helpful.".to_string(),
            messages: vec![
                Message::user("Check two files"),
                Message::assistant(
                    "",
                    None,
                    vec![
                        ToolCall {
                            id: "t1".into(),
                            name: "file_read".into(),
                            arguments: json!({"path": "a.txt"}),
                        },
                        ToolCall {
                            id: "t2".into(),
                            name: "file_read".into(),
                            arguments: json!({"path": "b.txt"}),
                        },
                    ],
                ),
                Message::tool_result("t1", "file_read", "alpha"),
                Message::tool_result("t2", "file_read", "beta"),
            ],
            tools: Vec::new(),
            temperature: Some(0.5),
            max_tokens: 1024,
            prompt_caching: true,
            thinking_budget: None,
        };

        let body = provider.build_body(&req);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(
            msgs.len(),
            3,
            "tool results must be merged into 1 user turn"
        );
        assert_eq!(msgs[2]["role"], "user");
        let blocks = msgs[2]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["tool_use_id"], "t1");
        assert_eq!(blocks[1]["tool_use_id"], "t2");
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
    }
}
