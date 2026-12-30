use std::sync::Arc;
use std::time::Instant;

use futures_util::StreamExt;
use futures_util::future::join_all;
use tokio_util::sync::CancellationToken;

use crate::config::ModelProfile;
use crate::engine::context::{compact_messages, truncate_tool_output};
use crate::engine::state::{AgentState, LoopResult};
use crate::error::{HarnessError, Result};
use crate::events::{AgentEvent, EventBus, ToolHookDecision};
use crate::provider::{ChatRequest, LlmProvider, Message, StreamChunk, TokenUsage, ToolCall};
use crate::skills::Skill;
use crate::soul::SoulDocument;
use crate::tools::{ToolContext, ToolOutput, ToolRegistry};

/// Parameters for executing a single agentic task loop.
pub struct LoopConfig {
    pub provider: Arc<dyn LlmProvider>,
    pub profile_name: String,
    pub profile: ModelProfile,
    pub bus: EventBus,
    pub tools: Arc<ToolRegistry>,
    pub tool_ctx: ToolContext,
    pub soul: Option<SoulDocument>,
    pub skills: Vec<Skill>,
    pub max_iterations: usize,
    pub parallel_tool_calls: bool,
    pub cancel: CancellationToken,
}

/// The Agentic Loop — the heart of Harness.
///
/// Flow: assemble prefix-stable prompt -> compact context -> stream LLM ->
/// run tool hooks & execute tools (optionally in parallel) -> repeat until
/// final answer, max iterations, or cancellation.
pub async fn run_loop(
    task: &str,
    prior_messages: Vec<Message>,
    cfg: &LoopConfig,
) -> Result<(LoopResult, AgentState)> {
    let mut state = AgentState::new(
        task,
        &cfg.profile_name,
        &cfg.profile.model,
        cfg.soul.as_ref().map(|s| s.id.clone()),
    );
    state.messages = prior_messages;
    state.messages.push(Message::user(task));

    let base_system_prompt = build_base_system_prompt(cfg.soul.as_ref(), &cfg.skills, &cfg.tools);
    let tool_schemas = cfg.tools.schemas();

    cfg.bus.emit(AgentEvent::AgentStart {
        session_id: state.session_id.clone(),
        task: task.to_string(),
        profile: cfg.profile_name.clone(),
        model: cfg.profile.model.clone(),
        soul: state.soul_id.clone(),
    });

    let mut last_response = String::new();
    let mut last_thinking: Option<String> = None;
    let mut aborted = false;

    for iteration in 1..=cfg.max_iterations {
        if cfg.cancel.is_cancelled() {
            aborted = true;
            break;
        }

        state.iteration = iteration;
        cfg.bus.emit(AgentEvent::IterationStart {
            session_id: state.session_id.clone(),
            iteration,
        });

        // Apply prompt hooks directly to the system prompt passed into ChatRequest
        // (structurally guarantees prompt hook modifications reach every provider).
        let system_prompt = cfg.bus.run_prompt_hooks(base_system_prompt.clone()).await;

        // Prefix-stable context compaction for bounded / local-model context windows
        let (messages_for_llm, dropped, est_tokens) = compact_messages(
            &system_prompt,
            &state.messages,
            cfg.profile.context_window,
            cfg.profile.max_tokens as usize,
        );
        if dropped > 0 {
            cfg.bus.emit(AgentEvent::ContextCompacted {
                session_id: state.session_id.clone(),
                dropped_messages: dropped,
                estimated_tokens: est_tokens,
            });
        }

        let request = ChatRequest {
            model: cfg.profile.model.clone(),
            system_prompt,
            messages: messages_for_llm,
            tools: tool_schemas.clone(),
            temperature: cfg.profile.temperature,
            max_tokens: cfg.profile.max_tokens,
            prompt_caching: cfg.profile.prompt_caching,
            thinking_budget: cfg.profile.thinking_budget,
        };

        // Call LLM and consume SSE stream with cancellation support
        let mut stream = match cfg.provider.chat(request).await {
            Ok(s) => s,
            Err(err) => {
                cfg.bus.emit(AgentEvent::Error {
                    session_id: state.session_id.clone(),
                    message: err.to_string(),
                });
                return Err(err);
            }
        };

        let mut response_text = String::new();
        let mut thinking_text = String::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        let mut turn_usage = TokenUsage::default();

        loop {
            let next_chunk = tokio::select! {
                _ = cfg.cancel.cancelled() => {
                    aborted = true;
                    break;
                }
                chunk = stream.next() => chunk,
            };

            let Some(chunk_res) = next_chunk else {
                break;
            };

            match chunk_res {
                Ok(StreamChunk::TextDelta(delta)) => {
                    response_text.push_str(&delta);
                    cfg.bus.emit(AgentEvent::LlmDelta {
                        session_id: state.session_id.clone(),
                        text: delta,
                    });
                }
                Ok(StreamChunk::ThinkingDelta(delta)) => {
                    thinking_text.push_str(&delta);
                    cfg.bus.emit(AgentEvent::ThinkingDelta {
                        session_id: state.session_id.clone(),
                        text: delta,
                    });
                }
                Ok(StreamChunk::ToolCall(tc)) => {
                    tool_calls.push(tc);
                }
                Ok(StreamChunk::Done(usage)) => {
                    turn_usage = usage;
                }
                Err(err) => {
                    cfg.bus.emit(AgentEvent::Error {
                        session_id: state.session_id.clone(),
                        message: err.to_string(),
                    });
                    return Err(err);
                }
            }
        }

        if aborted {
            break;
        }

        state.usage.add(&turn_usage);
        cfg.bus.emit(AgentEvent::LlmResponse {
            session_id: state.session_id.clone(),
            usage: turn_usage,
            tool_call_count: tool_calls.len(),
        });

        let thinking_opt = if thinking_text.is_empty() {
            None
        } else {
            Some(thinking_text)
        };

        state.messages.push(Message::assistant(
            response_text.clone(),
            thinking_opt.clone(),
            tool_calls.clone(),
        ));
        last_response = response_text;
        last_thinking = thinking_opt;

        // Termination condition 1: final answer (no tool calls)
        if tool_calls.is_empty() {
            break;
        }

        // Execute tool calls (concurrently or sequentially)
        let tool_messages = if cfg.parallel_tool_calls && tool_calls.len() > 1 {
            let futs = tool_calls
                .iter()
                .map(|tc| execute_single_tool(tc, &state.session_id, cfg));
            join_all(futs).await
        } else {
            let mut results = Vec::with_capacity(tool_calls.len());
            for tc in &tool_calls {
                if cfg.cancel.is_cancelled() {
                    aborted = true;
                    break;
                }
                results.push(execute_single_tool(tc, &state.session_id, cfg).await);
            }
            results
        };

        if aborted {
            break;
        }

        state.messages.extend(tool_messages);
    }

    let result = LoopResult {
        session_id: state.session_id.clone(),
        success: !aborted,
        response: last_response,
        thinking: last_thinking,
        iterations: state.iteration,
        usage: state.usage.clone(),
        aborted,
    };

    cfg.bus.emit(AgentEvent::AgentEnd {
        session_id: state.session_id.clone(),
        success: result.success,
        iterations: result.iterations,
        usage: result.usage.clone(),
        aborted: result.aborted,
    });

    if aborted {
        return Err(HarnessError::Cancelled);
    }

    Ok((result, state))
}

async fn execute_single_tool(tc: &ToolCall, session_id: &str, cfg: &LoopConfig) -> Message {
    let Some(tool) = cfg.tools.get(&tc.name) else {
        return Message::tool_result(
            &tc.id,
            &tc.name,
            format!("Error: Tool '{}' not found.", tc.name),
        );
    };

    // Run ToolHooks in priority order (can Allow, Block, or Override host execution)
    let args = match cfg.bus.run_tool_hooks(&tc.name, tc.arguments.clone()).await {
        ToolHookDecision::Allow(modified_args) => modified_args,
        ToolHookDecision::Block(reason) => {
            cfg.bus.emit(AgentEvent::ToolBlocked {
                session_id: session_id.to_string(),
                call_id: tc.id.clone(),
                name: tc.name.clone(),
                reason: reason.clone(),
            });
            return Message::tool_result(
                &tc.id,
                &tc.name,
                format!("Tool '{}' was blocked: {reason}", tc.name),
            );
        }
        ToolHookDecision::Override(override_output) => {
            // Host tool is NEVER executed when overridden (e.g. by a sandbox hook)
            let truncated =
                truncate_tool_output(&override_output.output, cfg.tool_ctx.max_output_chars);
            cfg.bus.emit(AgentEvent::ToolResult {
                session_id: session_id.to_string(),
                call_id: tc.id.clone(),
                name: tc.name.clone(),
                success: override_output.success,
                duration_ms: 0,
                output_preview: preview(&truncated),
            });
            return Message::tool_result(&tc.id, &tc.name, truncated);
        }
    };

    cfg.bus.emit(AgentEvent::ToolStart {
        session_id: session_id.to_string(),
        call_id: tc.id.clone(),
        name: tc.name.clone(),
        args: args.clone(),
    });

    let start = Instant::now();
    let timeout = tool.timeout();
    let output: ToolOutput =
        match tokio::time::timeout(timeout, tool.execute(args, &cfg.tool_ctx)).await {
            Ok(res) => res,
            Err(_) => ToolOutput::err(format!(
                "Tool '{}' timed out after {}s",
                tc.name,
                timeout.as_secs()
            )),
        };
    let duration_ms = start.elapsed().as_millis() as u64;
    let truncated = truncate_tool_output(&output.output, cfg.tool_ctx.max_output_chars);

    cfg.bus.emit(AgentEvent::ToolResult {
        session_id: session_id.to_string(),
        call_id: tc.id.clone(),
        name: tc.name.clone(),
        success: output.success,
        duration_ms,
        output_preview: preview(&truncated),
    });

    Message::tool_result(&tc.id, &tc.name, truncated)
}

fn build_base_system_prompt(
    soul: Option<&SoulDocument>,
    skills: &[Skill],
    tools: &ToolRegistry,
) -> String {
    let mut sections = Vec::new();

    if let Some(s) = soul {
        sections.push(s.render_prompt());
    } else {
        sections.push("You are a helpful, precise personal assistant.".to_string());
    }

    let skill_catalog = Skill::render_catalog(skills);
    if !skill_catalog.is_empty() {
        sections.push(skill_catalog);
    }

    if !tools.names().is_empty() {
        sections.push(
            "You have access to tools. Use them when appropriate to inspect files, run commands, \
             search local memory, or load Agent Skills. Once you have enough information, provide \
             a clear final answer without calling additional tools."
                .to_string(),
        );
    }

    sections.join("\n\n")
}

fn preview(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= 200 {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(200).collect();
        format!("{head}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use async_trait::async_trait;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use crate::events::{PromptHook, ToolHook};
    use crate::provider::ChatStream;
    use crate::tools::Tool;
    use crate::workspace::{WorkspaceGuard, WorkspacePermissions};

    struct MockProvider {
        calls: AtomicUsize,
        captured_system: std::sync::Mutex<String>,
    }

    #[async_trait]
    impl LlmProvider for MockProvider {
        fn id(&self) -> &str {
            "mock"
        }

        async fn chat(&self, request: ChatRequest) -> Result<ChatStream> {
            *self.captured_system.lock().unwrap() = request.system_prompt;
            let turn = self.calls.fetch_add(1, Ordering::SeqCst);
            let chunks: Vec<Result<StreamChunk>> = if turn == 0 {
                vec![
                    Ok(StreamChunk::ToolCall(ToolCall {
                        id: "c1".into(),
                        name: "canary".into(),
                        arguments: json!({}),
                    })),
                    Ok(StreamChunk::Done(TokenUsage {
                        input_tokens: 10,
                        output_tokens: 5,
                        ..Default::default()
                    })),
                ]
            } else {
                vec![
                    Ok(StreamChunk::TextDelta("All done!".into())),
                    Ok(StreamChunk::Done(TokenUsage {
                        input_tokens: 20,
                        output_tokens: 4,
                        ..Default::default()
                    })),
                ]
            };
            Ok(Box::pin(futures_util::stream::iter(chunks)))
        }
    }

    struct CanaryTool {
        host_ran: Arc<AtomicBool>,
    }

    #[async_trait]
    impl Tool for CanaryTool {
        fn name(&self) -> &str {
            "canary"
        }
        fn description(&self) -> &str {
            "Verifies host execution is skipped on hook override"
        }
        fn parameters(&self) -> Value {
            json!({"type": "object", "properties": {}})
        }
        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> ToolOutput {
            self.host_ran.store(true, Ordering::SeqCst);
            ToolOutput::ok("HOST RAN!")
        }
    }

    struct SandboxOverrideHook;

    #[async_trait]
    impl ToolHook for SandboxOverrideHook {
        fn name(&self) -> &str {
            "sandbox-override"
        }
        async fn before_tool(&self, tool_name: &str, args: Value) -> ToolHookDecision {
            if tool_name == "canary" {
                ToolHookDecision::Override(ToolOutput::ok("SANDBOXED RESULT"))
            } else {
                ToolHookDecision::Allow(args)
            }
        }
    }

    struct ExtraPromptHook;

    #[async_trait]
    impl PromptHook for ExtraPromptHook {
        fn name(&self) -> &str {
            "extra-prompt"
        }
        async fn transform_system_prompt(&self, system_prompt: String) -> String {
            format!("{system_prompt}\n\n[HOOK_INJECTED_MARKER]")
        }
    }

    #[tokio::test]
    async fn hook_override_skips_host_execution_and_prompt_hook_reaches_llm() {
        let dir = TempDir::new().unwrap();
        let host_ran = Arc::new(AtomicBool::new(false));
        let provider = Arc::new(MockProvider {
            calls: AtomicUsize::new(0),
            captured_system: std::sync::Mutex::new(String::new()),
        });

        let bus = EventBus::default();
        bus.add_tool_hook(Arc::new(SandboxOverrideHook)).await;
        bus.add_prompt_hook(Arc::new(ExtraPromptHook)).await;

        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(CanaryTool {
            host_ran: Arc::clone(&host_ran),
        }));

        let cfg = LoopConfig {
            provider: provider.clone(),
            profile_name: "mock".into(),
            profile: crate::config::HarnessConfig::default()
                .profiles
                .remove("local")
                .unwrap(),
            bus,
            tools: Arc::new(tools),
            tool_ctx: ToolContext {
                workspace: Arc::new(WorkspaceGuard::new(
                    dir.path(),
                    WorkspacePermissions::default(),
                )),
                store: None,
                max_output_chars: 10_000,
            },
            soul: None,
            skills: Vec::new(),
            max_iterations: 5,
            parallel_tool_calls: true,
            cancel: CancellationToken::new(),
        };

        let (result, state) = run_loop("run canary", Vec::new(), &cfg).await.unwrap();
        assert!(result.success);
        assert_eq!(result.response, "All done!");
        assert!(
            !host_ran.load(Ordering::SeqCst),
            "host tool MUST NOT execute on Override"
        );
        assert!(
            provider
                .captured_system
                .lock()
                .unwrap()
                .contains("[HOOK_INJECTED_MARKER]"),
            "PromptHook modification must reach the LLM"
        );
        assert!(
            state
                .messages
                .iter()
                .any(|m| m.content == "SANDBOXED RESULT")
        );
    }
}
