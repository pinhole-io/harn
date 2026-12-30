use super::*;

pub(in super::super) const MAX_SHELL_FAILURES: usize = 5;

pub(super) const MAX_SHELL_CMD_BYTES: usize = 120;

pub(super) const MAX_SHELL_REASON_BYTES: usize = 160;

pub(super) fn single_line_redacted(text: &str, max_bytes: usize) -> String {
    let redacted = crate::utilities::redact::redact_command(text.trim());
    let single_line = redacted
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    clip_utf8_bytes(&single_line, max_bytes)
}

/// Format a failed or refused shell tool event with bounded, redacted detail.
pub(in super::super) fn format_shell_failure(arguments: &str, error: &str, result: &str) -> String {
    let command = shell_command(arguments);
    let reason = if !error.trim().is_empty() {
        error.trim().to_string()
    } else if let Ok(value) = serde_json::from_str::<serde_json::Value>(result) {
        let exit = value.get("exit_code").and_then(serde_json::Value::as_i64);
        let detail = value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .or_else(|| {
                value
                    .get("stderr")
                    .and_then(serde_json::Value::as_str)
                    .filter(|text| !text.trim().is_empty())
            })
            .or_else(|| {
                value
                    .get("stdout")
                    .and_then(serde_json::Value::as_str)
                    .filter(|text| !text.trim().is_empty())
            })
            .unwrap_or("");
        match (exit, detail.is_empty()) {
            (Some(code), true) => format!("exit {code}"),
            (Some(code), false) => format!("exit {code}: {detail}"),
            (None, false) => detail.to_string(),
            (None, true) => "failed".to_string(),
        }
    } else {
        "failed".to_string()
    };
    let cmd = single_line_redacted(&command, MAX_SHELL_CMD_BYTES);
    let why = single_line_redacted(&reason, MAX_SHELL_REASON_BYTES);
    match (cmd.is_empty(), why.is_empty()) {
        (true, true) => "shell command failed".to_string(),
        (true, false) => why,
        (false, true) => format!("{cmd}: failed"),
        (false, false) => format!("{cmd}: {why}"),
    }
}

fn shell_command(arguments: &str) -> String {
    serde_json::from_str::<serde_json::Value>(arguments)
        .ok()
        .and_then(|value| {
            value
                .get("command")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// Marks a task that stopped because its child looped.
pub(super) const LOOPED_PREFIX: &str = "Stopped: the child repeated the same shell command";

/// Describe a looping child with its bounded, redacted command.
pub(in super::super) fn format_shell_loop(arguments: &str) -> String {
    let command = single_line_redacted(&shell_command(arguments), MAX_SHELL_CMD_BYTES);
    if command.is_empty() {
        format!("{LOOPED_PREFIX}.")
    } else {
        format!("{LOOPED_PREFIX}: {command}")
    }
}

pub(super) fn failure_fingerprint(failure: &str) -> String {
    let primary = failure
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    primary.to_lowercase().chars().take(160).collect()
}

pub(super) fn failure_text(report: &ChildReport) -> String {
    if !report.last_shell_ok
        && !report.shell_failures.is_empty()
        && !has_line(&report.text, "verdict: reject")
    {
        let mut out = String::from("Shell command(s) failed or were refused:\n");
        for item in &report.shell_failures {
            out.push_str("- ");
            out.push_str(item);
            out.push('\n');
        }
        return out.trim_end().to_string();
    }
    if report.text.is_empty() {
        "child returned no output".to_string()
    } else {
        report.text.chars().take(4_000).collect()
    }
}

pub(super) fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|item| item.trim() == line)
}
