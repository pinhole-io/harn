//! Protobuf view of a session. The jsonl file stays the source of truth.

use harn_protocol::v1::{self, ToolPhase};

use super::Session;
use super::format::{Body, ConversationOrigin, Entry, proto_image};

impl Session {
    /// Header, leaf, and every entry. Clients render the active path themselves.
    pub(crate) fn snapshot(&self) -> v1::SessionSnapshot {
        v1::SessionSnapshot {
            id: self.header.id.clone(),
            version: self.header.version,
            cwd: self.cwd().to_string(),
            parent_session: self.header.parent_session.clone().unwrap_or_default(),
            leaf_id: self.leaf_id.clone().unwrap_or_default(),
            entries: self.entries.iter().map(entry_proto).collect(),
            visibility: match self.visibility() {
                super::format::ConversationVisibility::Internal => {
                    v1::ConversationVisibility::Internal as i32
                }
                super::format::ConversationVisibility::User => {
                    v1::ConversationVisibility::User as i32
                }
            },
            created_at: self.header.timestamp.clone(),
            updated_at: self.updated_at().to_string(),
            preview: self.preview(),
            origin: match self.origin() {
                ConversationOrigin::User => v1::ConversationOrigin::User as i32,
                ConversationOrigin::Dispatcher => v1::ConversationOrigin::Dispatcher as i32,
            },
        }
    }
}

fn entry_proto(entry: &Entry) -> v1::SessionEntry {
    v1::SessionEntry {
        id: entry.id.clone(),
        parent_id: entry.parent_id.clone().unwrap_or_default(),
        timestamp: entry.timestamp.clone(),
        body: Some(body_proto(&entry.body)),
    }
}

fn body_proto(body: &Body) -> v1::session_entry::Body {
    match body {
        Body::User { text, images, .. } => v1::session_entry::Body::User(v1::SessionUser {
            text: text.clone(),
            images: images.iter().map(proto_image).collect(),
        }),
        Body::Assistant {
            text,
            model,
            thinking,
            reasoning,
            prompt_tokens,
            cached_tokens,
            ..
        } => v1::session_entry::Body::Assistant(v1::SessionAssistant {
            text: text.clone(),
            model: model.clone().unwrap_or_default(),
            thinking: thinking.clone().unwrap_or_default(),
            reasoning: reasoning.clone().unwrap_or_default(),
            prompt_tokens: *prompt_tokens,
            cached_tokens: *cached_tokens,
        }),
        Body::Tool {
            name,
            phase,
            ok,
            error,
            arguments,
            call_id,
            result,
            ..
        } => v1::session_entry::Body::Tool(v1::SessionTool {
            name: name.clone(),
            phase: tool_phase(phase),
            ok: *ok,
            error: error.clone(),
            arguments: arguments.clone(),
            call_id: call_id.clone(),
            result: result.clone(),
        }),
        Body::Model { model } => v1::session_entry::Body::ModelChange(v1::SessionModelChange {
            model: model.clone(),
        }),
        Body::Thinking { level } => {
            v1::session_entry::Body::ThinkingChange(v1::SessionThinkingChange {
                thinking_level: level.clone(),
            })
        }
        Body::Compaction {
            summary,
            first_kept_id,
            tokens_before,
        } => v1::session_entry::Body::Compaction(v1::SessionCompaction {
            summary: summary.clone(),
            first_kept_entry_id: first_kept_id.clone(),
            tokens_before: *tokens_before,
        }),
        Body::Branch { from_id, summary } => {
            v1::session_entry::Body::BranchSummary(v1::SessionBranchSummary {
                from_id: from_id.clone(),
                summary: summary.clone(),
            })
        }
        Body::Failure { text, command_id } => {
            v1::session_entry::Body::Failure(v1::SessionFailure {
                text: text.clone(),
                command_id: command_id.clone(),
            })
        }
    }
}

fn tool_phase(phase: &str) -> i32 {
    match phase {
        "call" => ToolPhase::Call as i32,
        "result" => ToolPhase::Result as i32,
        "blocked" => ToolPhase::Blocked as i32,
        _ => ToolPhase::Unspecified as i32,
    }
}
