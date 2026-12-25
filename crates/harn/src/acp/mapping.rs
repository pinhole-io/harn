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

fn agent_labels(value: &serde_json::Value) -> String {
    let mut labels = Vec::new();
    if let Some(tasks) = value.get("tasks").and_then(serde_json::Value::as_array) {
        for task in tasks {
            if let Some(label) = json_str(task, "label")
                && !labels.iter().any(|seen| seen == label)
            {
                labels.push(label.to_string());
            }
        }
    }
    if labels.is_empty()
        && let Some(label) = json_str(value, "label")
    {
        labels.push(label.to_string());
    }
    labels.join(", ")
}

/// Short, human-readable label for a shell command.
pub(crate) fn shell_summary(command: &str) -> String {
    let Some(first_line) = command.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return String::new();
    };
    let segment = skip_leading_cd(first_line);
    let tokens = split_shell_words(segment);
    let mut index = 0;
    while index < tokens.len() && is_env_assignment(&tokens[index]) {
        index += 1;
    }
    let Some(raw_program) = tokens.get(index) else {
        return first_line.to_string();
    };
    let program = std::path::Path::new(raw_program)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(raw_program.as_str());
    if let Some(sub) = cli_subcommand(program, &tokens[index + 1..]) {
        return format!("{program} {sub}");
    }
    segment.to_string()
}

fn skip_leading_cd(mut text: &str) -> &str {
    loop {
        let trimmed = text.trim_start();
        let Some(rest) = trimmed.strip_prefix("cd ") else {
            return trimmed;
        };
        let Some((_, after)) = rest.split_once("&&") else {
            return trimmed;
        };
        text = after;
    }
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn split_shell_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escape = false;
    for ch in text.chars() {
        if escape {
            current.push(ch);
            escape = false;
            continue;
        }
        if let Some(open) = quote {
            if open == '"' && ch == '\\' {
                escape = true;
            } else if ch == open {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '\\' => escape = true,
            '\'' | '"' => quote = Some(ch),
            ch if ch.is_whitespace() => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn cli_subcommand(program: &str, args: &[String]) -> Option<String> {
    let value_flags: &[&str] = match program {
        "cargo" => &[
            "--config",
            "-Z",
            "--manifest-path",
            "--target-dir",
            "--color",
            "-C",
            "--explain",
        ],
        "git" => &["-C", "-c", "--git-dir", "--work-tree", "--namespace"],
        "npm" | "pnpm" | "yarn" => &["--prefix", "-C", "--cwd", "--dir"],
        "docker" | "kubectl" => &["-H", "--host", "--context", "-n", "--namespace", "-f"],
        _ => return None,
    };
    let mut index = 0;
    while let Some(token) = args.get(index) {
        if token == "--" {
            return None;
        }
        if program == "cargo" && token.starts_with('+') {
            index += 1;
            continue;
        }
        if value_flags.contains(&token.as_str()) {
            index += 2;
            continue;
        }
        if token.starts_with('-') {
            index += 1;
            continue;
        }
        if matches!(program, "npm" | "pnpm" | "yarn")
            && token == "run"
            && let Some(script) = args.get(index + 1)
            && !script.starts_with('-')
        {
            return Some(format!("run {script}"));
        }
        return Some(token.clone());
    }
    None
}

fn labeled(verb: &str, detail: Option<&str>) -> String {
    match detail.map(str::trim).filter(|detail| !detail.is_empty()) {
        Some(detail) => format!("{verb} {detail}"),
        None => verb.to_string(),
    }
}

fn path_label(path: Option<&str>) -> Option<&str> {
    let path = path?;
    Some(
        std::path::Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or(path),
    )
}

fn json_str<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn json_value(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or(serde_json::Value::Null)
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect()
}

fn tool_output(event: &v1::ToolEvent) -> Option<serde_json::Value> {
    if !event.result.is_empty() {
        return Some(json_value_or_string(&event.result));
    }
    if !event.error.is_empty() {
        return Some(serde_json::Value::String(event.error.clone()));
    }
    None
}

fn json_value_or_string(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|_| serde_json::Value::String(text.to_string()))
}

fn subagent_status(state: i32) -> ToolCallStatus {
    match v1::SubAgentState::try_from(state) {
        Ok(v1::SubAgentState::Queued) => ToolCallStatus::Pending,
        Ok(
            v1::SubAgentState::Running
            | v1::SubAgentState::WaitingForApproval
            | v1::SubAgentState::Cancelling,
        ) => ToolCallStatus::InProgress,
        Ok(v1::SubAgentState::Completed) => ToolCallStatus::Completed,
        Ok(
            v1::SubAgentState::Failed
            | v1::SubAgentState::Cancelled
            | v1::SubAgentState::Interrupted,
        ) => ToolCallStatus::Failed,
        _ => ToolCallStatus::Pending,
    }
}

fn step_is_visible(step: &str) -> bool {
    let step = step.trim();
    !step.is_empty() && !matches!(step, "finished" | "queued" | "running")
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
    let mut content = Vec::new();
    if let Some(diff) = tool_diff(event) {
        content.push(ToolCallContent::Diff(diff));
    }
    let text = if !event.result.is_empty() {
        event.result.clone()
    } else if !event.ok && !event.error.is_empty() {
        event.error.clone()
    } else {
        String::new()
    };
    if !text.is_empty() {
        content.push(ToolCallContent::from(text_block(text)));
    }
    content
}

fn tool_diff(event: &v1::ToolEvent) -> Option<Diff> {
    if !matches!(event.name.as_str(), "write" | "apply_patch") {
        return None;
    }
    if !matches!(
        v1::ToolPhase::try_from(event.phase),
        Ok(v1::ToolPhase::Result)
    ) || !event.ok
    {
        return None;
    }
    let value = serde_json::from_str::<serde_json::Value>(&event.arguments).ok()?;
    let path = value.get("path").and_then(serde_json::Value::as_str)?;
    if path.is_empty() {
        return None;
    }
    let new_text = value
        .get("content")
        .or_else(|| value.get("patch"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    Some(Diff::new(path, new_text))
}

/// Plan entries from a successful `plan` tool result.
///
/// An empty plan clears the list. `None` leaves the current list in place.
pub(crate) fn plan_from_result(
    name: &str,
    arguments: &str,
    result: &str,
    ok: bool,
    phase: i32,
) -> Option<Plan> {
    let steps = crate::plan_wire::plan_steps(name, arguments, result, ok, phase)?;
    Some(Plan::new(
        steps
            .into_iter()
            .map(|step| {
                PlanEntry::new(
                    step.content,
                    plan_priority(Some(step.priority.as_str())),
                    plan_status(Some(step.status.as_str())),
                )
            })
            .collect(),
    ))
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
        HARN_USAGE_META, approval_from_option, approval_options, plan_from_result, prompt_parts,
        slash_command, stop_reason, tool_kind, tool_update, usage_update,
    };
    use agent_client_protocol::v1::schema::{
        ContentBlock, StopReason, TextContent, ToolCallContent, ToolCallStatus, ToolKind,
    };
    use harn_protocol::v1;

    #[test]
    fn usage_update_puts_last_call_cache_in_meta() {
        let update = usage_update(16_950, 1_000_000, Some(16_950), Some(15_104));
        assert_eq!(update.used, 16_950);
        assert_eq!(update.size, 1_000_000);
        let Some(meta) = update.meta else {
            panic!("cache meta");
        };
        let Some(harn) = meta
            .get(HARN_USAGE_META)
            .and_then(|value| value.as_object())
        else {
            panic!("harn usage object");
        };
        assert_eq!(
            harn.get("promptTokens").and_then(|value| value.as_u64()),
            Some(16_950)
        );
        assert_eq!(
            harn.get("cachedTokens").and_then(|value| value.as_u64()),
            Some(15_104)
        );

        let bare = usage_update(0, 200_000, None, None);
        assert!(bare.meta.is_none());
    }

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
                code: 0,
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
            result: String::new(),
            owner: String::new(),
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
        assert_eq!(started.title, "Read a");
        assert_eq!(started.status, ToolCallStatus::InProgress);
        assert!(started.raw_input.is_some());
        assert!(finished.fields.raw_input.is_none());
    }

    #[test]
    fn an_agents_call_uses_the_action_and_shares_the_result() {
        let call = v1::ToolEvent {
            command_id: "c".to_string(),
            name: "agents".to_string(),
            phase: v1::ToolPhase::Call as i32,
            ok: true,
            error: String::new(),
            arguments: r#"{"action":"spawn","label":"settings"}"#.to_string(),
            call_id: "call-9".to_string(),
            result: String::new(),
            owner: String::new(),
        };
        let result = v1::ToolEvent {
            phase: v1::ToolPhase::Result as i32,
            result: r#"{"ok":true}"#.to_string(),
            ..call.clone()
        };
        let ToolUpdate::Call(started) = tool_update(&call) else {
            panic!("call");
        };
        let ToolUpdate::Update(finished) = tool_update(&result) else {
            panic!("result");
        };
        assert_eq!(started.title, "Started settings");
        let owned = v1::ToolEvent {
            owner: "Explorer".to_string(),
            ..call.clone()
        };
        let ToolUpdate::Call(named) = tool_update(&owned) else {
            panic!("owned call");
        };
        assert_eq!(named.title, "Explorer: Started settings");
        assert_eq!(started.name.as_deref(), Some("agents"));
        assert_eq!(finished.tool_call_id, started.tool_call_id);
        assert_eq!(
            finished.fields.raw_output,
            Some(serde_json::json!({"ok": true}))
        );
        assert!(text_of(finished.fields.content.as_deref().unwrap_or(&[])).contains("ok"));
    }

    #[test]
    fn spawn_title_uses_tasks_without_duplicating_top_level_label() {
        let call = v1::ToolEvent {
            command_id: "c".to_string(),
            name: "agents".to_string(),
            phase: v1::ToolPhase::Call as i32,
            ok: true,
            error: String::new(),
            arguments: r#"{"action":"spawn","label":"review-core","tasks":[{"label":"review-core"},{"label":"review-config"},{"label":"review-tests"}]}"#.to_string(),
            call_id: "call-10".to_string(),
            result: String::new(),
            owner: String::new(),
        };
        let ToolUpdate::Call(started) = tool_update(&call) else {
            panic!("call");
        };
        assert_eq!(
            started.title,
            "Started review-core, review-config, review-tests"
        );
    }

    #[test]
    fn shell_title_summarizes_cargo_and_git_commands() {
        let clippy = v1::ToolEvent {
            command_id: "c".to_string(),
            name: "shell".to_string(),
            phase: v1::ToolPhase::Call as i32,
            ok: true,
            error: String::new(),
            arguments: r#"{"command":"cargo --config 'patch.\"https://github.com/pinhole-io/superglue\"' clippy --offline --locked --all-targets -- -D warnings"}"#.to_string(),
            call_id: "call-11".to_string(),
            result: String::new(),
            owner: String::new(),
        };
        let ToolUpdate::Call(clippy_call) = tool_update(&clippy) else {
            panic!("clippy");
        };
        assert_eq!(clippy_call.title, "Run cargo clippy");

        let git = v1::ToolEvent {
            arguments: r#"{"command":"cd /work/repo && git -C /work/repo status --short"}"#
                .to_string(),
            ..clippy.clone()
        };
        let ToolUpdate::Call(git_call) = tool_update(&git) else {
            panic!("git");
        };
        assert_eq!(git_call.title, "Run git status");

        let simple = v1::ToolEvent {
            arguments: r#"{"command":"echo a: b"}"#.to_string(),
            ..clippy
        };
        let ToolUpdate::Call(simple_call) = tool_update(&simple) else {
            panic!("simple");
        };
        assert_eq!(simple_call.title, "Run echo a: b");
    }

    #[test]
    fn a_running_sub_agent_keeps_summary_content_empty_until_finished() {
        let running = super::subagent_card(&v1::SubAgentSummary {
            id: "a1".to_string(),
            label: "review-core".to_string(),
            profile: v1::SubAgentProfile::Explorer as i32,
            state: v1::SubAgentState::Running as i32,
            run_number: 1,
            current_step: "read state.rs".to_string(),
            result: String::new(),
            error: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            resumable: false,
            agent_id: "harn/explorer".to_string(),
        });
        assert_eq!(running.status, ToolCallStatus::InProgress);
        assert!(running.content.is_empty());

        let failed = super::subagent_card(&v1::SubAgentSummary {
            id: "a1".to_string(),
            label: "review-core".to_string(),
            profile: v1::SubAgentProfile::Explorer as i32,
            state: v1::SubAgentState::Failed as i32,
            run_number: 1,
            current_step: "shell cargo clippy".to_string(),
            result: String::new(),
            error: "build failed".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
            resumable: false,
            agent_id: "harn/explorer".to_string(),
        });
        assert_eq!(failed.status, ToolCallStatus::Failed);
        assert!(text_of(&failed.content).contains("Failed: build failed"));
    }

    #[test]
    fn a_completed_sub_agent_keeps_its_label_and_last_step() {
        let card = super::subagent_card(&v1::SubAgentSummary {
            id: "a1".to_string(),
            label: "Read settings".to_string(),
            profile: v1::SubAgentProfile::Explorer as i32,
            state: v1::SubAgentState::Completed as i32,
            run_number: 1,
            current_step: "tool: read".to_string(),
            result: "done".to_string(),
            error: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            resumable: false,
            agent_id: "harn/explorer".to_string(),
        });
        assert_eq!(card.title, "Read settings");
        assert_eq!(card.status, ToolCallStatus::Completed);
        let text = text_of(&card.content);
        assert!(text.contains("tool: read"));
        assert!(text.contains("done"));
        assert!(!text.contains("finished"));
    }

    #[test]
    fn a_commit_becomes_a_plan_and_delete_clears_it() {
        let phase = v1::ToolPhase::Result as i32;
        let committed = plan_from_result(
            "plan",
            r#"{"action":"commit","tasks":[{"title":"Add the route"}]}"#,
            r#"{"message":"plan committed to registry"}"#,
            true,
            phase,
        )
        .unwrap_or_else(|| panic!("plan"));
        assert_eq!(committed.entries.len(), 1);
        assert_eq!(committed.entries[0].content, "Add the route");
        assert_eq!(
            committed.entries[0].priority,
            agent_client_protocol::v1::schema::PlanEntryPriority::Medium
        );
        assert_eq!(
            committed.entries[0].status,
            agent_client_protocol::v1::schema::PlanEntryStatus::Pending
        );
        let cleared = plan_from_result("plan", r#"{"action":"delete"}"#, "", true, phase)
            .unwrap_or_else(|| panic!("clear"));
        assert!(cleared.entries.is_empty());
        assert!(
            plan_from_result(
                "plan",
                r#"{"action":"get"}"#,
                r#"{"tasks":[{"title":"Read"}]}"#,
                true,
                phase
            )
            .is_none()
        );
    }

    fn text_of(content: &[ToolCallContent]) -> String {
        content
            .iter()
            .filter_map(|item| match item {
                ToolCallContent::Content(block) => match &block.content {
                    ContentBlock::Text(text) => Some(text.text.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    use super::ToolUpdate;
}
