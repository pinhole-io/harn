//! Replay a stored transcript as session updates.

use agent_client_protocol::v1::schema::{ContentChunk, SessionUpdate};
use harn_protocol::v1::{self, session_entry::Body};

use super::mapping::{self, ToolUpdate};

/// Updates for one transcript, in entry order.
pub(crate) fn replay(entries: &[v1::SessionEntry]) -> Vec<SessionUpdate> {
    let mut updates = Vec::new();
    for entry in entries {
        match entry.body.as_ref() {
            Some(Body::User(user)) => {
                updates.push(chunk(SessionUpdate::UserMessageChunk, &user.text));
            }
            Some(Body::Assistant(assistant)) => {
                if !assistant.reasoning.is_empty() {
                    updates.push(chunk(
                        SessionUpdate::AgentThoughtChunk,
                        &assistant.reasoning,
                    ));
                }
                if !assistant.text.is_empty() {
                    updates.push(chunk(SessionUpdate::AgentMessageChunk, &assistant.text));
                }
            }
            Some(Body::Tool(tool)) => updates.extend(replay_tool(entry.id.as_str(), tool)),
            _ => {}
        }
    }
    updates
}

fn chunk(kind: fn(ContentChunk) -> SessionUpdate, text: &str) -> SessionUpdate {
    kind(ContentChunk::new(mapping::text_block(text)))
}

fn replay_tool(entry_id: &str, tool: &v1::SessionTool) -> Vec<SessionUpdate> {
    let mut event = v1::ToolEvent {
        command_id: entry_id.to_string(),
        name: tool.name.clone(),
        phase: tool.phase,
        ok: tool.ok,
        error: tool.error.clone(),
        arguments: tool.arguments.clone(),
        call_id: if tool.call_id.is_empty() {
            format!("legacy-{entry_id}")
        } else {
            tool.call_id.clone()
        },
    };
    let mut updates = Vec::new();
    if tool.phase != v1::ToolPhase::Call as i32 {
        event.phase = v1::ToolPhase::Call as i32;
        if let ToolUpdate::Call(call) = mapping::tool_update(&event) {
            updates.push(SessionUpdate::ToolCall(call));
        }
        event.phase = tool.phase;
    }
    match mapping::tool_update(&event) {
        ToolUpdate::Call(call) => updates.push(SessionUpdate::ToolCall(call)),
        ToolUpdate::Update(update) => updates.push(SessionUpdate::ToolCallUpdate(update)),
    }
    if let Some(plan) = mapping::plan_from_result(&tool.name, &tool.arguments, tool.ok) {
        updates.push(SessionUpdate::Plan(plan));
    }
    updates
}

#[cfg(test)]
mod tests {
    use super::replay;
    use agent_client_protocol::v1::schema::SessionUpdate;
    use harn_protocol::v1::{self, session_entry::Body};

    #[test]
    fn replay_keeps_user_then_assistant_then_tool() {
        let entries = vec![
            entry(
                "1",
                Body::User(v1::SessionUser {
                    text: "hi".to_string(),
                    images: Vec::new(),
                }),
            ),
            entry(
                "2",
                Body::Assistant(v1::SessionAssistant {
                    text: "hello".to_string(),
                    model: String::new(),
                    thinking: String::new(),
                    reasoning: "think".to_string(),
                    prompt_tokens: None,
                    cached_tokens: None,
                }),
            ),
            entry(
                "3",
                Body::Tool(v1::SessionTool {
                    name: "read".to_string(),
                    phase: v1::ToolPhase::Result as i32,
                    ok: true,
                    error: String::new(),
                    arguments: "{}".to_string(),
                    call_id: "call-1".to_string(),
                }),
            ),
        ];
        let updates = replay(&entries);
        assert!(matches!(updates[0], SessionUpdate::UserMessageChunk(_)));
        assert!(matches!(updates[1], SessionUpdate::AgentThoughtChunk(_)));
        assert!(matches!(updates[2], SessionUpdate::AgentMessageChunk(_)));
        assert!(matches!(updates[3], SessionUpdate::ToolCall(_)));
        assert!(matches!(updates[4], SessionUpdate::ToolCallUpdate(_)));
    }

    fn entry(id: &str, body: Body) -> v1::SessionEntry {
        v1::SessionEntry {
            id: id.to_string(),
            parent_id: String::new(),
            timestamp: String::new(),
            body: Some(body),
        }
    }
}
