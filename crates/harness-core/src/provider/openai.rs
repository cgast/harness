use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Value, json};

use crate::error::Result;
use crate::provider::{
    ChatRequest, ChatStream, LlmProvider, Role, StreamChunk, TokenUsage, ToolCall, send_with_retry,
};

/// OpenAI-compatible Chat Completions provider.
///
/// Works seamlessly with local inference engines (`llama-server`, `mlx-lm`, Ollama, vLLM, LM Studio)
/// as well as OpenAI and OpenRouter. Supports both `reasoning_content` fields and inline
/// `<think>...</think>` blocks emitted by local open-weights reasoning models.
pub struct OpenAiCompatProvider {
    base_url: String,
    api_key: Option<String>,
    client: reqwest::Client,
}

impl OpenAiCompatProvider {
    pub fn new(base_url: String, api_key: Option<String>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            client,
        })
    }

    fn build_body(&self, req: &ChatRequest) -> Value {
        let mut messages = Vec::with_capacity(req.messages.len() + 1);
        if !req.system_prompt.is_empty() {
            messages.push(json!({
                "role": "system",
                "content": req.system_prompt,
            }));
        }

        for msg in &req.messages {
            match msg.role {
                Role::System => {
                    messages.push(json!({ "role": "system", "content": msg.content }));
                }
                Role::User => {
                    messages.push(json!({ "role": "user", "content": msg.content }));
                }
                Role::Assistant => {
                    if msg.tool_calls.is_empty() {
                        messages.push(json!({ "role": "assistant", "content": msg.content }));
                    } else {
                        let calls: Vec<Value> = msg
                            .tool_calls
                            .iter()
                            .map(|tc| {
                                json!({
                                    "id": tc.id,
                                    "type": "function",
                                    "function": {
                                        "name": tc.name,
                                        "arguments": tc.arguments.to_string(),
                                    }
                                })
                            })
                            .collect();
                        let content_val = if msg.content.is_empty() {
                            Value::Null
                        } else {
                            Value::String(msg.content.clone())
                        };
                        messages.push(json!({
                            "role": "assistant",
                            "content": content_val,
                            "tool_calls": calls,
                        }));
                    }
                }
                Role::Tool => {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": msg.tool_call_id.as_deref().unwrap_or(""),
                        "content": msg.content,
                    }));
                }
            }
        }

        let mut body = json!({
            "model": req.model,
            "messages": messages,
            "stream": true,
            "stream_options": { "include_usage": true },
            "max_tokens": req.max_tokens,
        });

        if let Some(temp) = req.temperature {
            body["temperature"] = json!(temp);
        }

        if !req.tools.is_empty() {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters,
                        }
                    })
                })
                .collect();
            body["tools"] = Value::Array(tools);
        }

        body
    }
}

#[async_trait]
impl LlmProvider for OpenAiCompatProvider {
    fn id(&self) -> &str {
        "openai_compat"
    }

    async fn chat(&self, request: ChatRequest) -> Result<ChatStream> {
        let url = format!("{}/chat/completions", self.base_url);
        let body = self.build_body(&request);
        let api_key = self.api_key.clone();
        let client = self.client.clone();

        let response = send_with_retry("openai_compat", || {
            let mut req = client.post(&url).json(&body);
            if let Some(ref key) = api_key {
                req = req.bearer_auth(key);
            }
            req.send()
        })
        .await?;

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<StreamChunk>>(64);

        tokio::spawn(async move {
            let mut byte_stream = response.bytes_stream();
            let mut line_buf = String::new();
            let mut tool_acc: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
            let mut usage = TokenUsage::default();
            let mut think_parser = ThinkTagParser::new();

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

                    if line.is_empty() || line == "data: [DONE]" {
                        continue;
                    }
                    let Some(payload) = line.strip_prefix("data: ") else {
                        continue;
                    };
                    let Ok(json) = serde_json::from_str::<Value>(payload) else {
                        continue;
                    };

                    if let Some(u) = json.get("usage").and_then(Value::as_object) {
                        if let Some(i) = u.get("prompt_tokens").and_then(Value::as_u64) {
                            usage.input_tokens = i;
                        }
                        if let Some(o) = u.get("completion_tokens").and_then(Value::as_u64) {
                            usage.output_tokens = o;
                        }
                        if let Some(cached) = u
                            .get("prompt_tokens_details")
                            .and_then(|d| d.get("cached_tokens"))
                            .and_then(Value::as_u64)
                        {
                            usage.cache_read_tokens = cached;
                        }
                    }

                    let Some(choice) = json
                        .get("choices")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                    else {
                        continue;
                    };

                    if let Some(delta) = choice.get("delta") {
                        // Reasoning field used by DeepSeek, Qwen, vLLM, llama-server
                        if let Some(reasoning) = delta
                            .get("reasoning_content")
                            .or_else(|| delta.get("reasoning"))
                            .and_then(Value::as_str)
                        {
                            if !reasoning.is_empty()
                                && tx
                                    .send(Ok(StreamChunk::ThinkingDelta(reasoning.to_string())))
                                    .await
                                    .is_err()
                            {
                                return;
                            }
                        }

                        // Regular content (with inline <think>...</think> separation)
                        if let Some(content) = delta.get("content").and_then(Value::as_str) {
                            for chunk in think_parser.push(content) {
                                if tx.send(Ok(chunk)).await.is_err() {
                                    return;
                                }
                            }
                        }

                        // Incremental tool call assembly
                        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                            for tc in calls {
                                let idx =
                                    tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                                let entry = tool_acc.entry(idx).or_insert_with(|| {
                                    (String::new(), String::new(), String::new())
                                });
                                if let Some(id) = tc.get("id").and_then(Value::as_str) {
                                    if !id.is_empty() {
                                        entry.0 = id.to_string();
                                    }
                                }
                                if let Some(func) = tc.get("function") {
                                    if let Some(name) = func.get("name").and_then(Value::as_str) {
                                        if !name.is_empty() {
                                            entry.1.push_str(name);
                                        }
                                    }
                                    if let Some(args) =
                                        func.get("arguments").and_then(Value::as_str)
                                    {
                                        entry.2.push_str(args);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Flush any remaining buffered text from `<think>` parser
            for chunk in think_parser.finish() {
                if tx.send(Ok(chunk)).await.is_err() {
                    return;
                }
            }

            // Emit all accumulated tool calls once at the end of the stream
            for (idx, (id, name, raw_args)) in tool_acc {
                if name.is_empty() {
                    continue;
                }
                let arguments = serde_json::from_str(&raw_args).unwrap_or_else(|_| json!({}));
                let call_id = if id.is_empty() {
                    format!("call_{idx}")
                } else {
                    id
                };
                if tx
                    .send(Ok(StreamChunk::ToolCall(ToolCall {
                        id: call_id,
                        name,
                        arguments,
                    })))
                    .await
                    .is_err()
                {
                    return;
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

/// Incrementally separates inline `<think>...</think>` blocks emitted by local
/// reasoning models (Qwen3, DeepSeek-R1, etc.) into `ThinkingDelta` vs `TextDelta`.
struct ThinkTagParser {
    in_think: bool,
    pending: String,
}

impl ThinkTagParser {
    fn new() -> Self {
        Self {
            in_think: false,
            pending: String::new(),
        }
    }

    fn push(&mut self, input: &str) -> Vec<StreamChunk> {
        self.pending.push_str(input);
        let mut out = Vec::new();

        loop {
            let tag = if self.in_think { "</think>" } else { "<think>" };
            if let Some(pos) = self.pending.find(tag) {
                let before = self.pending[..pos].to_string();
                self.pending.drain(..pos + tag.len());
                if !before.is_empty() {
                    out.push(if self.in_think {
                        StreamChunk::ThinkingDelta(before)
                    } else {
                        StreamChunk::TextDelta(before)
                    });
                }
                self.in_think = !self.in_think;
            } else {
                // Keep a tiny tail in case a tag splits across SSE chunks
                let keep = tag.len() - 1;
                if self.pending.len() > keep {
                    let mut split_at = self.pending.len() - keep;
                    while split_at > 0 && !self.pending.is_char_boundary(split_at) {
                        split_at -= 1;
                    }
                    if split_at > 0 {
                        let safe = self.pending[..split_at].to_string();
                        self.pending.drain(..split_at);
                        out.push(if self.in_think {
                            StreamChunk::ThinkingDelta(safe)
                        } else {
                            StreamChunk::TextDelta(safe)
                        });
                    }
                }
                break;
            }
        }

        out
    }

    fn finish(&mut self) -> Vec<StreamChunk> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let rest = std::mem::take(&mut self.pending);
        vec![if self.in_think {
            StreamChunk::ThinkingDelta(rest)
        } else {
            StreamChunk::TextDelta(rest)
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn think_tag_parser_handles_chunked_boundaries() {
        let mut parser = ThinkTagParser::new();
        let mut thinking = String::new();
        let mut text = String::new();

        for piece in ["<thi", "nk>step 1", " step 2</thi", "nk>Final answer!"] {
            for chunk in parser.push(piece) {
                match chunk {
                    StreamChunk::ThinkingDelta(s) => thinking.push_str(&s),
                    StreamChunk::TextDelta(s) => text.push_str(&s),
                    _ => {}
                }
            }
        }
        for chunk in parser.finish() {
            match chunk {
                StreamChunk::ThinkingDelta(s) => thinking.push_str(&s),
                StreamChunk::TextDelta(s) => text.push_str(&s),
                _ => {}
            }
        }

        assert_eq!(thinking, "step 1 step 2");
        assert_eq!(text, "Final answer!");
    }
}
