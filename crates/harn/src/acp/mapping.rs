//! Map harn events and prompts onto Agent Client Protocol values.

use std::path::PathBuf;

use agent_client_protocol::v1::schema::{
    ContentBlock, Diff, EmbeddedResourceResource, PermissionOption, PermissionOptionKind, Plan,
    PlanEntry, PlanEntryPriority, PlanEntryStatus, StopReason, TextContent, ToolCall,
    ToolCallContent, ToolCallLocation, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
    ToolKind,
};
#[cfg(test)]
use agent_client_protocol::v1::schema::{EmbeddedResource, ResourceLink, TextResourceContents};
use harn_protocol::v1::{self, agent_event::Event};

pub(crate) const SOURCE: &str = "acp";

/// Permission choices for one approval question.
pub(crate) fn approval_options() -> Vec<PermissionOption> {
    vec![
        PermissionOption::new("allow_once", "Allow once", PermissionOptionKind::AllowOnce),
        PermissionOption::new(
            "allow_always",
            "Allow for this session",
            PermissionOptionKind::AllowAlways,
        ),
        PermissionOption::new(
            "reject_once",
            "Reject once",
            PermissionOptionKind::RejectOnce,
        ),
        PermissionOption::new(
            "reject_always",
            "Reject for this session",
            PermissionOptionKind::RejectAlways,
        ),
    ]
}

/// Map a permission option id to an approval answer.
pub(crate) fn approval_from_option(option_id: &str) -> Option<v1::ApprovalAnswer> {
    let (decision, scope) = match option_id {
        "allow_once" => (v1::ApprovalDecision::Allow, v1::ApprovalScope::Once),
        "allow_always" => (v1::ApprovalDecision::Allow, v1::ApprovalScope::Session),
        "reject_once" => (v1::ApprovalDecision::Deny, v1::ApprovalScope::Once),
        "reject_always" => (v1::ApprovalDecision::Deny, v1::ApprovalScope::Session),
        _ => return None,
    };
    Some(v1::ApprovalAnswer {
        decision: decision as i32,
        scope: scope as i32,
    })
}

/// Why a turn stopped, when this event ends the turn.
pub(crate) fn stop_reason(event: &v1::AgentEvent) -> Option<StopReason> {
    match event.event.as_ref()? {
        Event::Assistant(_) => Some(StopReason::EndTurn),
        Event::PromptCancelled(_) => Some(StopReason::Cancelled),
        Event::Error(error) if error.message.contains("tool round") => {
            Some(StopReason::MaxTurnRequests)
        }
        Event::Error(error) if error.message.contains("refus") => Some(StopReason::Refusal),
        Event::Error(error) if error.message == "turn cancelled" => Some(StopReason::Cancelled),
        Event::Error(_) => Some(StopReason::EndTurn),
        _ => None,
    }
}

/// Render prompt blocks as text plus image attachments.
pub(crate) fn prompt_parts(blocks: &[ContentBlock]) -> (String, Vec<v1::ImageAttachment>) {
    let mut text = String::new();
    let mut images = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text(value) => push_text(&mut text, &value.text),
            ContentBlock::ResourceLink(link) => {
                push_text(&mut text, &format!("[{}]({})", link.name, link.uri));
            }
            ContentBlock::Resource(resource) => match &resource.resource {
                EmbeddedResourceResource::TextResourceContents(contents) => {
                    push_text(&mut text, &contents.text);
                }
                EmbeddedResourceResource::BlobResourceContents(_) => {
                    push_text(&mut text, "[binary resource]");
                }
                _ => push_text(&mut text, "[unsupported resource]"),
            },
            ContentBlock::Image(image) => {
                if let Ok(data) = base64::Engine::decode(
                    &base64::engine::general_purpose::STANDARD,
                    image.data.as_bytes(),
                ) {
                    images.push(v1::ImageAttachment {
                        data,
                        media_type: image.mime_type.clone(),
                        filename: String::new(),
                    });
                }
            }
            ContentBlock::Audio(_) => push_text(&mut text, "[audio]"),
            _ => push_text(&mut text, "[unsupported content]"),
        }
    }
    (text, images)
}

fn push_text(text: &mut String, next: &str) {
    if !text.is_empty() && !next.is_empty() {
        text.push('\n');
    }
    text.push_str(next);
}

/// A prompt that names one slash command.
pub(crate) fn slash_command(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/')?;
    if rest.is_empty() || rest.starts_with('/') {
        return None;
    }
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    if name.is_empty()
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return None;
    }
    Some((name, args.trim()))
}

/// Tool kind for a harn tool name.
pub(crate) fn tool_kind(name: &str) -> ToolKind {
    match name {
        "read" => ToolKind::Read,
        "write" | "apply_patch" => ToolKind::Edit,
        "delete" => ToolKind::Delete,
        "grep" | "ls" => ToolKind::Search,
        "shell" => ToolKind::Execute,
        "fetch" => ToolKind::Fetch,
        "plan" => ToolKind::Think,
        _ if name.starts_with("process_") => ToolKind::Execute,
        _ => ToolKind::Other,
    }
}

/// One tool event as a new call or an update.
pub(crate) fn tool_update(event: &v1::ToolEvent) -> ToolUpdate {
    let id = if event.call_id.is_empty() {
        format!("tool-{}", event.command_id)
    } else {
        event.call_id.clone()
    };
    let status = match v1::ToolPhase::try_from(event.phase) {
        Ok(v1::ToolPhase::Call) => ToolCallStatus::Pending,
        Ok(v1::ToolPhase::Result) if event.ok => ToolCallStatus::Completed,
        Ok(v1::ToolPhase::Result) | Ok(v1::ToolPhase::Blocked) => ToolCallStatus::Failed,
        _ => ToolCallStatus::Failed,
    };
    let locations = tool_locations(&event.arguments);
    let content = tool_content(event);
    let raw_output = if matches!(
        v1::ToolPhase::try_from(event.phase),
        Ok(v1::ToolPhase::Result | v1::ToolPhase::Blocked)
    ) {
        Some(if event.error.is_empty() {
            serde_json::Value::String(event.arguments.clone())
        } else {
            serde_json::Value::String(event.error.clone())
        })
    } else {
        None
    };
    if matches!(
        v1::ToolPhase::try_from(event.phase),
        Ok(v1::ToolPhase::Call)
    ) {
        ToolUpdate::Call(
            ToolCall::new(id, event.name.clone())
                .name(event.name.clone())
                .kind(tool_kind(&event.name))
                .status(status)
                .locations(locations)
                .content(content)
                .raw_input(
                    serde_json::from_str(&event.arguments).unwrap_or(serde_json::Value::Null),
                ),
        )
    } else {
        ToolUpdate::Update(ToolCallUpdate::new(
            id,
            ToolCallUpdateFields::new()
                .status(status)
                .content(content)
                .locations(locations)
                .raw_output(raw_output),
        ))
    }
}

pub(crate) enum ToolUpdate {
    Call(ToolCall),
    Update(ToolCallUpdate),
}

fn tool_locations(arguments: &str) -> Vec<ToolCallLocation> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(arguments) else {
        return Vec::new();
    };
    let Some(path) = value.get("path").and_then(serde_json::Value::as_str) else {
        return Vec::new();
    };
    if path.is_empty() {
        Vec::new()
    } else {
        vec![ToolCallLocation::new(PathBuf::from(path))]
    }
}

fn tool_content(event: &v1::ToolEvent) -> Vec<ToolCallContent> {
    if !matches!(event.name.as_str(), "write" | "apply_patch") {
        return Vec::new();
    }
    if !matches!(
        v1::ToolPhase::try_from(event.phase),
        Ok(v1::ToolPhase::Result)
    ) || !event.ok
    {
        return Vec::new();
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&event.arguments) else {
        return Vec::new();
    };
    let path = value
        .get("path")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let new_text = value
        .get("content")
        .or_else(|| value.get("patch"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if path.is_empty() {
        return Vec::new();
    }
    vec![ToolCallContent::Diff(Diff::new(path, new_text))]
}

/// Plan entries from a successful `plan` tool result.
pub(crate) fn plan_from_result(name: &str, arguments: &str, ok: bool) -> Option<Plan> {
    if name != "plan" || !ok {
        return None;
    }
    let value = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    let entries = value.get("entries")?.as_array()?;
    let mapped = entries
        .iter()
        .filter_map(|entry| {
            let content = entry.get("content")?.as_str()?;
            Some(PlanEntry::new(
                content,
                plan_priority(entry.get("priority").and_then(serde_json::Value::as_str)),
                plan_status(entry.get("status").and_then(serde_json::Value::as_str)),
            ))
        })
        .collect::<Vec<_>>();
    if mapped.is_empty() {
        None
    } else {
        Some(Plan::new(mapped))
    }
}

fn plan_priority(value: Option<&str>) -> PlanEntryPriority {
    match value {
        Some("high") => PlanEntryPriority::High,
        Some("low") => PlanEntryPriority::Low,
        _ => PlanEntryPriority::Medium,
    }
}

fn plan_status(value: Option<&str>) -> PlanEntryStatus {
    match value {
        Some("in_progress") => PlanEntryStatus::InProgress,
        Some("completed") => PlanEntryStatus::Completed,
        _ => PlanEntryStatus::Pending,
    }
}

/// A text block for a session update.
pub(crate) fn text_block(text: impl Into<String>) -> ContentBlock {
    ContentBlock::Text(TextContent::new(text))
}

/// Embedded text for a resource block.
#[cfg(test)]
fn embedded_text(text: impl Into<String>, uri: impl Into<String>) -> ContentBlock {
    ContentBlock::Resource(EmbeddedResource::new(
        EmbeddedResourceResource::TextResourceContents(TextResourceContents::new(text, uri)),
    ))
}

/// A resource link block.
#[cfg(test)]
fn resource_link(name: impl Into<String>, uri: impl Into<String>) -> ContentBlock {
    ContentBlock::ResourceLink(ResourceLink::new(name, uri))
}

#[cfg(test)]
mod tests {
    use super::{
        approval_from_option, approval_options, prompt_parts, slash_command, stop_reason,
        tool_kind, tool_update,
    };
    use agent_client_protocol::v1::schema::{ContentBlock, StopReason, TextContent, ToolKind};
    use harn_protocol::v1;

    #[test]
    fn approval_options_cover_once_and_session() {
        let ids = approval_options()
            .into_iter()
            .map(|option| option.option_id.0.to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            ["allow_once", "allow_always", "reject_once", "reject_always"]
        );
        assert!(approval_from_option("allow_always").is_some());
        assert!(approval_from_option("other").is_none());
    }

    #[test]
    fn stop_reasons_follow_the_event() {
        let assistant = v1::AgentEvent {
            event: Some(v1::agent_event::Event::Assistant(v1::Assistant {
                text: "done".to_string(),
                command_id: "c".to_string(),
                prompt_tokens: None,
                cached_tokens: None,
            })),
        };
        assert_eq!(stop_reason(&assistant), Some(StopReason::EndTurn));
        let cancelled = v1::AgentEvent {
            event: Some(v1::agent_event::Event::PromptCancelled(
                v1::PromptCancelled {
                    command_id: "c".to_string(),
                },
            )),
        };
        assert_eq!(stop_reason(&cancelled), Some(StopReason::Cancelled));
        let error = v1::AgentEvent {
            event: Some(v1::agent_event::Event::Error(v1::ErrorEvent {
                message: "turn cancelled".to_string(),
                command_id: "c".to_string(),
            })),
        };
        assert_eq!(stop_reason(&error), Some(StopReason::Cancelled));
    }

    #[test]
    fn slash_commands_keep_the_argument() {
        assert_eq!(slash_command("/compact now"), Some(("compact", "now")));
        assert_eq!(slash_command("hello"), None);
        assert_eq!(slash_command("/"), None);
    }

    #[test]
    fn prompt_text_includes_links_and_resources() {
        let (text, images) = prompt_parts(&[
            ContentBlock::Text(TextContent::new("see")),
            super::resource_link("note", "file:///note"),
            super::embedded_text("body", "mem://1"),
        ]);
        assert!(text.contains("see"));
        assert!(text.contains("note"));
        assert!(text.contains("body"));
        assert!(images.is_empty());
    }

    #[test]
    fn tool_kinds_follow_the_name() {
        assert_eq!(tool_kind("read"), ToolKind::Read);
        assert_eq!(tool_kind("apply_patch"), ToolKind::Edit);
        assert_eq!(tool_kind("process_start"), ToolKind::Execute);
    }

    #[test]
    fn a_call_and_a_result_share_the_call_id() {
        let call = v1::ToolEvent {
            command_id: "c".to_string(),
            name: "read".to_string(),
            phase: v1::ToolPhase::Call as i32,
            ok: true,
            error: String::new(),
            arguments: r#"{"path":"/tmp/a"}"#.to_string(),
            call_id: "call-7".to_string(),
        };
        let result = v1::ToolEvent {
            phase: v1::ToolPhase::Result as i32,
            ..call.clone()
        };
        let ToolUpdate::Call(started) = tool_update(&call) else {
            panic!("call");
        };
        let ToolUpdate::Update(finished) = tool_update(&result) else {
            panic!("result");
        };
        assert_eq!(started.tool_call_id.0.as_ref(), "call-7");
        assert_eq!(finished.tool_call_id.0.as_ref(), "call-7");
        assert_eq!(started.locations.len(), 1);
    }

    use super::ToolUpdate;
}
