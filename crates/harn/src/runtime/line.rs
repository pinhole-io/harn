use super::*;

pub(super) fn lines_from(snapshot: &v1::SessionSnapshot) -> Vec<ThreadLine> {
    let mut by_id = std::collections::HashMap::new();
    for entry in &snapshot.entries {
        by_id.insert(entry.id.as_str(), entry);
    }
    let mut chain = Vec::new();
    let mut cursor = snapshot.leaf_id.as_str();
    let mut guard = 0usize;
    while !cursor.is_empty() && guard < 10_000 {
        let Some(entry) = by_id.get(cursor) else {
            break;
        };
        chain.push(*entry);
        cursor = entry.parent_id.as_str();
        guard += 1;
    }
    chain.reverse();
    let mut lines = Vec::new();
    for entry in chain {
        match entry.body.as_ref() {
            Some(v1::session_entry::Body::User(user)) if !user.text.is_empty() => {
                lines.push(ThreadLine {
                    kind: LineKind::User,
                    text: user.text.clone(),
                });
            }
            Some(v1::session_entry::Body::Assistant(reply)) => {
                if !reply.reasoning.is_empty() {
                    lines.push(ThreadLine {
                        kind: LineKind::Thinking,
                        text: clip_chars(&reply.reasoning, 8_000),
                    });
                }
                if !reply.text.is_empty() {
                    lines.push(ThreadLine {
                        kind: LineKind::Assistant,
                        text: reply.text.clone(),
                    });
                }
            }
            Some(v1::session_entry::Body::Tool(tool)) => {
                let text = tool_line(&tool.name, tool.phase, &tool.error, &tool.arguments);
                if !text.is_empty() {
                    lines.push(ThreadLine {
                        kind: LineKind::Tool,
                        text,
                    });
                }
            }
            _ => {}
        }
    }
    lines
}

pub(super) fn cap_lines(lines: Vec<ThreadLine>) -> Vec<ThreadLine> {
    const MAX_BYTES: usize = 256 * 1024;
    const MAX_LINES: usize = 200;
    let mut kept = Vec::new();
    let mut bytes = 0usize;
    for line in lines.into_iter().rev() {
        if kept.len() == MAX_LINES {
            break;
        }
        let next = bytes.saturating_add(line.text.len());
        if next > MAX_BYTES && !kept.is_empty() {
            break;
        }
        bytes = next;
        kept.push(line);
    }
    kept.reverse();
    kept
}

pub(super) fn filter_paths(query: &str, paths: &[String]) -> Vec<String> {
    const MAX: usize = 20;
    let needle = query.trim().to_lowercase();
    let mut starts = Vec::new();
    let mut rest = Vec::new();
    for path in paths {
        let lower = path.to_lowercase();
        if needle.is_empty() || lower.starts_with(&needle) || name_starts(&lower, &needle) {
            starts.push(path.clone());
        } else if lower.contains(&needle) {
            rest.push(path.clone());
        }
        if needle.is_empty() && starts.len() == MAX {
            break;
        }
    }
    starts.truncate(MAX);
    if starts.len() < MAX {
        let room = MAX - starts.len();
        starts.extend(rest.into_iter().take(room));
    }
    starts
}

pub(super) fn name_starts(path: &str, needle: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let name = name.trim_end_matches('/');
    name.starts_with(needle)
}

pub(super) fn tool_ask(approval: &v1::ApprovalQuestion) -> ToolAsk {
    let command = approval
        .resources
        .iter()
        .find_map(|resource| resource.strip_prefix("command://").map(str::to_string));
    let path = approval.resources.iter().find_map(|resource| {
        if resource.starts_with('/') {
            Some(resource.clone())
        } else {
            resource.strip_prefix("client://").map(str::to_string)
        }
    });
    ToolAsk {
        tool: approval.tool.clone(),
        detail: approval.detail.clone(),
        command,
        path,
    }
}

pub(super) fn approval_command(
    command_id: &str,
    request_id: &str,
    answer: ToolAnswer,
) -> v1::UiCommand {
    let decision = match answer {
        ToolAnswer::Allow => v1::ApprovalDecision::Allow,
        ToolAnswer::Deny => v1::ApprovalDecision::Deny,
    };
    v1::UiCommand {
        command_id: command_id.to_string(),
        source: SOURCE.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::AnswerInput(v1::AnswerInput {
            request_id: request_id.to_string(),
            answer: Some(v1::answer_input::Answer::Approval(v1::ApprovalAnswer {
                decision: decision as i32,
                scope: v1::ApprovalScope::Once as i32,
            })),
            agent_id: String::new(),
        })),
    }
}

pub(super) const NOT_IN_WINDOW: &[&str] = &["agents", "dispatcher", "lua"];

pub(super) fn window_plugins(ids: &[String], known: &[&str]) -> Vec<String> {
    let mut plugins = known_ids(ids, known);
    plugins.retain(|id| !NOT_IN_WINDOW.contains(&id.as_str()));
    plugins.retain(|id| id != "porque" && id != "keel");
    ensure_plugin(&mut plugins, "sessions");
    plugins
}

pub(super) fn known_ids(ids: &[String], known: &[&str]) -> Vec<String> {
    ids.iter()
        .filter(|id| known.contains(&id.as_str()))
        .cloned()
        .collect()
}

pub(super) fn known_plugin_settings(
    settings: &crate::turns::PluginSettings,
    known: &[&str],
) -> crate::turns::PluginSettings {
    settings
        .iter()
        .filter(|(id, _)| known.contains(&id.as_str()))
        .map(|(id, values)| (id.clone(), values.clone()))
        .collect()
}

pub(super) fn ensure_plugin(plugins: &mut Vec<String>, id: &str) {
    if plugins.iter().any(|plugin| plugin == id) {
        return;
    }
    plugins.push(id.to_string());
}

pub(super) fn decode_frame(frame: &[u8]) -> Option<AgentEventEnvelope> {
    let mut decoder = FrameDecoder::new();
    let payloads = decoder.push(frame).ok()?;
    let payload = payloads.first()?;
    decode_message(payload).ok()
}

pub(super) fn clip(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if out.len() + ch.len_utf8() > ERROR_LIMIT {
            break;
        }
        out.push(ch);
    }
    out
}
