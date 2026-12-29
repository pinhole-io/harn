use super::*;

pub(super) fn agent_labels(value: &serde_json::Value) -> String {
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

pub(super) fn skip_leading_cd(mut text: &str) -> &str {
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

pub(super) fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(super) fn split_shell_words(text: &str) -> Vec<String> {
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

pub(super) fn cli_subcommand(program: &str, args: &[String]) -> Option<String> {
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

pub(super) fn labeled(verb: &str, detail: Option<&str>) -> String {
    match detail.map(str::trim).filter(|detail| !detail.is_empty()) {
        Some(detail) => format!("{verb} {detail}"),
        None => verb.to_string(),
    }
}

pub(super) fn path_label(path: Option<&str>) -> Option<&str> {
    let path = path?;
    Some(
        std::path::Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or(path),
    )
}

pub(super) fn json_str<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

pub(super) fn json_value(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or(serde_json::Value::Null)
}

pub(super) fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect()
}

pub(super) fn tool_output(event: &v1::ToolEvent) -> Option<serde_json::Value> {
    if !event.result.is_empty() {
        return Some(json_value_or_string(&event.result));
    }
    if !event.error.is_empty() {
        return Some(serde_json::Value::String(event.error.clone()));
    }
    None
}

pub(super) fn json_value_or_string(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|_| serde_json::Value::String(text.to_string()))
}

pub(super) fn subagent_status(state: i32) -> ToolCallStatus {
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

pub(super) fn step_is_visible(step: &str) -> bool {
    let step = step.trim();
    !step.is_empty() && !matches!(step, "finished" | "queued" | "running")
}

pub(crate) enum ToolUpdate {
    Call(ToolCall),
    Update(ToolCallUpdate),
}

pub(super) fn tool_locations(arguments: &str) -> Vec<ToolCallLocation> {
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

pub(super) fn tool_content(event: &v1::ToolEvent) -> Vec<ToolCallContent> {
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

pub(super) fn tool_diff(event: &v1::ToolEvent) -> Option<Diff> {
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

pub(super) fn plan_priority(value: Option<&str>) -> PlanEntryPriority {
    match value {
        Some("high") => PlanEntryPriority::High,
        Some("low") => PlanEntryPriority::Low,
        _ => PlanEntryPriority::Medium,
    }
}

pub(super) fn plan_status(value: Option<&str>) -> PlanEntryStatus {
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
pub(super) fn embedded_text(text: impl Into<String>, uri: impl Into<String>) -> ContentBlock {
    ContentBlock::Resource(EmbeddedResource::new(
        EmbeddedResourceResource::TextResourceContents(TextResourceContents::new(text, uri)),
    ))
}

/// A resource link block.
#[cfg(test)]
pub(super) fn resource_link(name: impl Into<String>, uri: impl Into<String>) -> ContentBlock {
    ContentBlock::ResourceLink(ResourceLink::new(name, uri))
}
