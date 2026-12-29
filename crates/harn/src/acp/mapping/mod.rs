//! Map harn events and prompts onto Agent Client Protocol values.

use std::path::PathBuf;

use agent_client_protocol::v1::schema::{
    ContentBlock, Diff, EmbeddedResourceResource, PermissionOption, PermissionOptionKind, Plan,
    PlanEntry, PlanEntryPriority, PlanEntryStatus, StopReason, TextContent, ToolCall,
    ToolCallContent, ToolCallLocation, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
    ToolKind, UsageUpdate,
};
#[cfg(test)]
use agent_client_protocol::v1::schema::{EmbeddedResource, ResourceLink, TextResourceContents};
use harn_protocol::v1::{self, agent_event::Event};

mod tool;

pub(crate) use tool::{ToolUpdate, plan_from_result, shell_summary, text_block};
use tool::{
    agent_labels, json_str, json_value, labeled, path_label, step_is_visible, subagent_status,
    tool_content, tool_locations, tool_output, truncate_chars,
};
#[cfg(test)]
use tool::{embedded_text, resource_link};

pub(crate) const SOURCE: &str = "acp";
/// ACP `_meta` key for last-call prompt cache counts.
pub(crate) const HARN_USAGE_META: &str = "harn";

/// Build a usage update. Last-call cache counts go in `_meta.harn` when present.
pub(crate) fn usage_update(
    used: u64,
    size: u64,
    prompt_tokens: Option<u32>,
    cached_tokens: Option<u32>,
) -> UsageUpdate {
    let mut update = UsageUpdate::new(used, size);
    let mut harn = serde_json::Map::new();
    if let Some(prompt) = prompt_tokens {
        harn.insert("promptTokens".into(), serde_json::json!(prompt));
    }
    if let Some(cached) = cached_tokens {
        harn.insert("cachedTokens".into(), serde_json::json!(cached));
    }
    if !harn.is_empty() {
        let mut meta = serde_json::Map::new();
        meta.insert(HARN_USAGE_META.into(), serde_json::Value::Object(harn));
        update = update.meta(meta);
    }
    update
}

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
    let title = owned_title(&event.owner, &tool_title(&event.name, &event.arguments));
    let status = tool_status(event);
    let locations = tool_locations(&event.arguments);
    let content = tool_content(event);
    let is_call = matches!(
        v1::ToolPhase::try_from(event.phase),
        Ok(v1::ToolPhase::Call)
    );
    if is_call {
        ToolUpdate::Call(
            ToolCall::new(id, title)
                .name(event.name.clone())
                .kind(tool_kind(&event.name))
                .status(status)
                .locations(locations)
                .content(content)
                .raw_input(json_value(&event.arguments)),
        )
    } else {
        let mut fields = ToolCallUpdateFields::new()
            .title(title)
            .name(event.name.clone())
            .status(status)
            .locations(locations)
            .raw_output(tool_output(event));
        if !content.is_empty() {
            fields = fields.content(content);
        }
        ToolUpdate::Update(ToolCallUpdate::new(id, fields))
    }
}

/// Title, status, and body for one sub-agent row.
pub(crate) struct AgentCard {
    pub(crate) title: String,
    pub(crate) status: ToolCallStatus,
    pub(crate) content: Vec<ToolCallContent>,
}

/// One sub-agent summary as a stable tool card.
pub(crate) fn subagent_card(summary: &v1::SubAgentSummary) -> AgentCard {
    let title = if summary.label.trim().is_empty() {
        "Agent".to_string()
    } else {
        summary.label.trim().to_string()
    };
    let status = subagent_status(summary.state);
    let content = match status {
        ToolCallStatus::Pending | ToolCallStatus::InProgress => Vec::new(),
        ToolCallStatus::Completed | ToolCallStatus::Failed | _ => {
            let mut lines = Vec::new();
            if step_is_visible(&summary.current_step) {
                lines.push(summary.current_step.trim().to_string());
            }
            if !summary.result.trim().is_empty() {
                lines.push(summary.result.trim().to_string());
            } else if !summary.error.trim().is_empty() {
                if status == ToolCallStatus::Failed {
                    lines.push(format!("Failed: {}", summary.error.trim()));
                } else {
                    lines.push(summary.error.trim().to_string());
                }
            } else if lines.is_empty() {
                lines.push(terminal_fallback(summary.state).to_string());
            }
            vec![ToolCallContent::from(text_block(lines.join("\n")))]
        }
    };
    AgentCard {
        title,
        status,
        content,
    }
}

fn terminal_fallback(state: i32) -> &'static str {
    match v1::SubAgentState::try_from(state) {
        Ok(v1::SubAgentState::Completed) => "Done",
        Ok(v1::SubAgentState::Cancelled) => "Cancelled",
        Ok(v1::SubAgentState::Interrupted) => "Interrupted",
        _ => "Failed",
    }
}

fn tool_status(event: &v1::ToolEvent) -> ToolCallStatus {
    match v1::ToolPhase::try_from(event.phase) {
        Ok(v1::ToolPhase::Call) => ToolCallStatus::InProgress,
        Ok(v1::ToolPhase::Result) if event.ok => ToolCallStatus::Completed,
        _ => ToolCallStatus::Failed,
    }
}

fn owned_title(owner: &str, title: &str) -> String {
    let owner = owner.trim();
    if owner.is_empty() {
        title.to_string()
    } else {
        truncate_chars(&format!("{owner}: {title}"), 120)
    }
}

fn tool_title(name: &str, arguments: &str) -> String {
    let value =
        serde_json::from_str::<serde_json::Value>(arguments).unwrap_or(serde_json::Value::Null);
    let title = match name {
        "read" => labeled("Read", path_label(json_str(&value, "path"))),
        "write" => labeled("Write", path_label(json_str(&value, "path"))),
        "delete" => labeled("Delete", path_label(json_str(&value, "path"))),
        "ls" => labeled("List", path_label(json_str(&value, "path"))),
        "grep" => labeled(
            "Search",
            json_str(&value, "pattern").or_else(|| path_label(json_str(&value, "path"))),
        ),
        "shell" | "process_start" => {
            let summary = json_str(&value, "command").map(shell_summary);
            labeled("Run", summary.as_deref())
        }
        "fetch" => labeled("Fetch", json_str(&value, "url")),
        "apply_patch" => labeled("Edit", path_label(json_str(&value, "path"))),
        "plan" => "Update plan".to_string(),
        "agents" => agents_title(&value),
        _ => name.to_string(),
    };
    truncate_chars(&title, 120)
}

fn agents_title(value: &serde_json::Value) -> String {
    match agent_action(value) {
        "spawn" => {
            let labels = agent_labels(value);
            if labels.is_empty() {
                "Starting agents".to_string()
            } else {
                format!("Started {labels}")
            }
        }
        "wait" => "Waiting for agents".to_string(),
        "list" => "Checking agents".to_string(),
        "status" => "Checking agent".to_string(),
        "cancel" => "Cancelling agent".to_string(),
        "log" => "Reading agent log".to_string(),
        "graph" => "Agent plan".to_string(),
        _ => "Agents".to_string(),
    }
}

fn agent_action(value: &serde_json::Value) -> &'static str {
    match json_str(value, "action") {
        Some("spawn") => "spawn",
        Some("wait") => "wait",
        Some("list") => "list",
        Some("status") => "status",
        Some("cancel") => "cancel",
        Some("log") => "log",
        Some("graph") => "graph",
        _ if value.get("tasks").is_some()
            || json_str(value, "label").is_some()
            || json_str(value, "prompt").is_some() =>
        {
            "spawn"
        }
        _ if json_str(value, "id").is_some()
            || json_str(value, "task_id").is_some()
            || json_str(value, "agent_id").is_some()
            || value.get("ids").is_some() =>
        {
            "wait"
        }
        _ => "other",
    }
}

#[cfg(test)]
mod tests;
