//! Replay a stored transcript as session updates.

use agent_client_protocol::v1::schema::{
    CompactionId, CompactionStatus, CompactionUpdate, ContentChunk, MessageId, SessionUpdate,
};
use harn_protocol::v1::{self, session_entry::Body};

use super::mapping::{self, ToolUpdate};

/// Updates for one transcript, in entry order.
///
/// A stored compaction is included only when the client advertised `session.compaction`.
pub(crate) fn replay(entries: &[v1::SessionEntry], compaction: bool) -> Vec<SessionUpdate> {
    let mut updates = Vec::new();
    for entry in entries {
        match entry.body.as_ref() {
            Some(Body::User(user)) => {
                updates.push(chunk(
                    SessionUpdate::UserMessageChunk,
                    &user.text,
                    &entry.id,
                ));
            }
            Some(Body::Assistant(assistant)) => {
                if !assistant.reasoning.is_empty() {
                    updates.push(chunk(
                        SessionUpdate::AgentThoughtChunk,
                        &assistant.reasoning,
                        &entry.id,
                    ));
                }
                if !assistant.text.is_empty() {
                    updates.push(chunk(
                        SessionUpdate::AgentMessageChunk,
                        &assistant.text,
                        &entry.id,
                    ));
                }
            }
            Some(Body::Tool(tool)) => updates.extend(replay_tool(entry.id.as_str(), tool)),
            Some(Body::Compaction(stored)) if compaction && !stored.summary.is_empty() => {
                updates.push(SessionUpdate::CompactionUpdate(
                    CompactionUpdate::new(
                        CompactionId::new(entry.id.clone()),
                        CompactionStatus::Completed,
                    )
                    .summary(vec![mapping::text_block(stored.summary.clone())]),
                ));
            }
            _ => {}
        }
    }
    updates
}

fn chunk(kind: fn(ContentChunk) -> SessionUpdate, text: &str, message_id: &str) -> SessionUpdate {
    let chunk = ContentChunk::new(mapping::text_block(text));
    kind(if message_id.is_empty() {
        chunk
    } else {
        chunk.message_id(MessageId::new(message_id.to_string()))
    })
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
        result: tool.result.clone(),
        owner: String::new(),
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
    if let Some(plan) = mapping::plan_from_result(
        &tool.name,
        &tool.arguments,
        &tool.result,
        tool.ok,
        tool.phase,
    ) {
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
                    result: String::new(),
                }),
            ),
        ];
        let updates = replay(&entries, false);
        assert!(matches!(updates[0], SessionUpdate::UserMessageChunk(_)));
        assert!(matches!(updates[1], SessionUpdate::AgentThoughtChunk(_)));
        assert!(matches!(updates[2], SessionUpdate::AgentMessageChunk(_)));
        assert!(matches!(updates[3], SessionUpdate::ToolCall(_)));
        assert!(matches!(updates[4], SessionUpdate::ToolCallUpdate(_)));
    }

    #[test]
    fn compaction_is_replayed_only_when_the_client_advertises_it() {
        let entries = vec![entry(
            "9",
            Body::Compaction(v1::SessionCompaction {
                summary: "kept".to_string(),
                first_kept_entry_id: "1".to_string(),
                tokens_before: 10,
            }),
        )];
        assert!(replay(&entries, false).is_empty());
        assert!(matches!(
            replay(&entries, true).as_slice(),
            [SessionUpdate::CompactionUpdate(_)]
        ));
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
