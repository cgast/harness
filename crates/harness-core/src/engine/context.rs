use crate::provider::{Message, Role};

/// Estimate token count conservatively (~4 characters per token + small structural overhead).
pub fn estimate_tokens(text: &str) -> usize {
    (text.len() / 4).max(1)
}

pub fn estimate_message_tokens(msg: &Message) -> usize {
    let mut total = estimate_tokens(&msg.content) + 8;
    for tc in &msg.tool_calls {
        total += estimate_tokens(&tc.name) + estimate_tokens(&tc.arguments.to_string()) + 12;
    }
    total
}

/// Truncate overly long tool outputs while preserving both the beginning and end
/// (critical for stack traces, build errors, and smaller local-model context windows).
pub fn truncate_tool_output(output: &str, max_chars: usize) -> String {
    if output.chars().count() <= max_chars || max_chars < 64 {
        return output.to_string();
    }
    let head_len = (max_chars * 2) / 3;
    let tail_len = max_chars - head_len;

    let head: String = output.chars().take(head_len).collect();
    let total_chars = output.chars().count();
    let skipped = total_chars.saturating_sub(head_len + tail_len);
    let tail: String = output.chars().skip(total_chars - tail_len).collect();

    format!("{head}\n\n... [{skipped} characters truncated] ...\n\n{tail}")
}

/// Prefix-stable context compaction:
/// Keeps the initial user task (`messages[0]`) and the newest turns within `budget_tokens`,
/// dropping the oldest middle turns on whole-turn boundaries so a `tool_result` is never
/// orphaned from its preceding `assistant` tool-call message.
///
/// Returns `(compacted_messages, dropped_count, estimated_tokens)`.
pub fn compact_messages(
    system_prompt: &str,
    messages: &[Message],
    context_window: usize,
    reserve_output_tokens: usize,
) -> (Vec<Message>, usize, usize) {
    let sys_tokens = estimate_tokens(system_prompt);
    let budget = context_window
        .saturating_sub(reserve_output_tokens)
        .saturating_sub(sys_tokens)
        .max(1024);

    let total: usize = messages.iter().map(estimate_message_tokens).sum();
    if total <= budget || messages.len() <= 2 {
        return (messages.to_vec(), 0, total + sys_tokens);
    }

    // Group messages into atomic turns so Assistant(tool_calls) + following Tool results stay together
    let mut turns: Vec<Vec<Message>> = Vec::new();
    let mut i = 0;
    while i < messages.len() {
        let mut group = vec![messages[i].clone()];
        if messages[i].role == Role::Assistant && !messages[i].tool_calls.is_empty() {
            i += 1;
            while i < messages.len() && messages[i].role == Role::Tool {
                group.push(messages[i].clone());
                i += 1;
            }
        } else {
            i += 1;
        }
        turns.push(group);
    }

    if turns.len() <= 2 {
        return (messages.to_vec(), 0, total + sys_tokens);
    }

    // Always keep turn 0 (the initial user task)
    let first_turn = turns.remove(0);
    let first_tokens: usize = first_turn.iter().map(estimate_message_tokens).sum();
    let mut remaining_budget = budget.saturating_sub(first_tokens + 32);

    // Keep as many most-recent turns as fit
    let mut kept_tail: Vec<Vec<Message>> = Vec::new();
    let mut dropped_msgs = 0usize;
    for turn in turns.into_iter().rev() {
        let turn_tokens: usize = turn.iter().map(estimate_message_tokens).sum();
        if turn_tokens <= remaining_budget || kept_tail.is_empty() {
            remaining_budget = remaining_budget.saturating_sub(turn_tokens);
            kept_tail.push(turn);
        } else {
            dropped_msgs += turn.len();
        }
    }
    kept_tail.reverse();

    let mut result = first_turn;
    if dropped_msgs > 0 {
        result.push(Message::user(format!(
            "[Context compacted: {dropped_msgs} earlier intermediate messages omitted to stay within the model's context window.]"
        )));
    }
    for turn in kept_tail {
        result.extend(turn);
    }

    let final_tokens = sys_tokens + result.iter().map(estimate_message_tokens).sum::<usize>();
    (result, dropped_msgs, final_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ToolCall;
    use serde_json::json;

    #[test]
    fn truncate_preserves_head_and_tail() {
        let long = format!("{}{}{}", "A".repeat(100), "M".repeat(500), "Z".repeat(100));
        let out = truncate_tool_output(&long, 150);
        assert!(out.starts_with("AAAA"));
        assert!(out.ends_with("ZZZZ"));
        assert!(out.contains("truncated"));
    }

    #[test]
    fn compaction_keeps_tool_pairs_intact() {
        let big = "x".repeat(8000); // ~2000 tokens, exceeds budget of ~1500 tokens
        let msgs = vec![
            Message::user("Initial goal"),
            Message::assistant(
                "calling old tool",
                None,
                vec![ToolCall {
                    id: "old".into(),
                    name: "shell".into(),
                    arguments: json!({"command": "ls"}),
                }],
            ),
            Message::tool_result("old", "shell", big.clone()),
            Message::assistant(
                "calling recent tool",
                None,
                vec![ToolCall {
                    id: "new".into(),
                    name: "file_read".into(),
                    arguments: json!({"path": "a.txt"}),
                }],
            ),
            Message::tool_result("new", "file_read", "short result"),
        ];

        let (compacted, dropped, _) = compact_messages("sys", &msgs, 2500, 1000);
        assert_eq!(
            dropped, 2,
            "old assistant+tool pair must be dropped together"
        );
        assert_eq!(compacted[0].content, "Initial goal");
        // Ensure no orphaned tool message exists
        for (idx, m) in compacted.iter().enumerate() {
            if m.role == Role::Tool {
                assert!(idx > 0 && compacted[idx - 1].role == Role::Assistant);
            }
        }
    }
}
