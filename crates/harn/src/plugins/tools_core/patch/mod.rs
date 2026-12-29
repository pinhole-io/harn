//! In-process `apply_patch` for workspace files.
//!
//! Grammar matches the Codex apply_patch shape: `@@` headers seek, then
//! ` `/`-`/`+` lines replace. Matching searches forward from the last hit.

use std::path::{Path, PathBuf};

use super::file::{MAX_FILE_BYTES, required_str};
use super::path;

mod line;
mod path_host;

use line::{
    apply_hunks, commit, display_name, is_body_line, parse_add_lines, parse_at_header, plan,
    preview, remember_target,
};
#[cfg(test)]
use path_host::write_host;

const MAX_PATCH_BYTES: usize = MAX_FILE_BYTES as usize;
const MAX_FILES: usize = 8;
const MAX_HUNKS: usize = 32;
const PREVIEW_CHARS: usize = 96;

const BEGIN: &str = "*** Begin Patch";
const END: &str = "*** End Patch";
const UPDATE: &str = "*** Update File: ";
const ADD: &str = "*** Add File: ";
const DELETE: &str = "*** Delete File: ";
const EOF_MARK: &str = "*** End of File";

/// Apply a patch document under `root`.
pub(super) async fn apply(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
) -> Result<serde_json::Value, String> {
    let document = required_str(arguments, "patch")?;
    if document.len() > MAX_PATCH_BYTES {
        return Err("patch too large".to_string());
    }
    let ops = parse(document)?;
    let planned = plan(root, &ops, sandbox).await?;
    commit(root, planned, sandbox).await?;
    Ok(serde_json::json!({"ok": true}))
}

/// Apply a patch through the editor filesystem.
///
/// A delete operation fails the patch before any write. The editor has no delete call.
pub(crate) async fn apply_delegated(
    root: &Path,
    arguments: &serde_json::Value,
    client: &crate::turns::ClientSession,
) -> Result<serde_json::Value, String> {
    let document = required_str(arguments, "patch")?;
    if document.len() > MAX_PATCH_BYTES {
        return Err("patch too large".to_string());
    }
    let ops = parse(document)?;
    if ops.iter().any(|op| matches!(op, Op::Delete { .. })) {
        return Err("client filesystem cannot delete".to_string());
    }
    let mut planned = Vec::with_capacity(ops.len());
    let mut seen = Vec::with_capacity(ops.len());
    for op in &ops {
        let raw = op.path().to_string();
        let root_buf = root.to_path_buf();
        let resolved = super::file::blocking_io(move || {
            path::resolve_mutable(&root_buf, &raw).map_err(ToString::to_string)
        })
        .await?;
        remember_target(&mut seen, &resolved)?;
        match op {
            Op::Update { hunks, .. } => {
                let before = read_editor(client, &resolved).await?;
                let after = apply_hunks(&before, hunks, &display_name(op.path()))?;
                if after.len() > MAX_FILE_BYTES as usize {
                    return Err("file too large".to_string());
                }
                planned.push((resolved, after));
            }
            Op::Add { lines, .. } => {
                if editor_exists(client, &resolved).await? {
                    return Err("already exists".to_string());
                }
                let mut content = lines.join("\n");
                if !lines.is_empty() {
                    content.push('\n');
                }
                if content.len() > MAX_FILE_BYTES as usize {
                    return Err("file too large".to_string());
                }
                planned.push((resolved, content));
            }
            Op::Delete { .. } => return Err("client filesystem cannot delete".to_string()),
        }
    }
    for (path, content) in planned {
        write_editor(client, &path, &content).await?;
    }
    Ok(serde_json::json!({"ok": true}))
}

async fn read_editor(client: &crate::turns::ClientSession, path: &Path) -> Result<String, String> {
    let answer = client
        .broker
        .request(harn_protocol::v1::client_request::Request::FsRead(
            harn_protocol::v1::ClientFsRead {
                path: path.to_string_lossy().into_owned(),
                line: 1,
                limit: u32::MAX,
            },
        ))
        .await
        .map_err(|_| "editor read failed".to_string())?;
    answer.text()
}

async fn editor_exists(client: &crate::turns::ClientSession, path: &Path) -> Result<bool, String> {
    match read_editor(client, path).await {
        Ok(_) => Ok(true),
        Err(error) if error == "not found" => Ok(false),
        Err(error) => Err(error),
    }
}

async fn write_editor(
    client: &crate::turns::ClientSession,
    path: &Path,
    content: &str,
) -> Result<(), String> {
    let answer = client
        .broker
        .request(harn_protocol::v1::client_request::Request::FsWrite(
            harn_protocol::v1::ClientFsWrite {
                path: path.to_string_lossy().into_owned(),
                content: content.to_string(),
            },
        ))
        .await
        .map_err(|_| "editor write failed".to_string())?;
    answer.text().map(|_| ())
}

/// Relative paths named in patch file headers, in order.
pub(crate) fn header_paths(document: &str) -> Result<Vec<String>, String> {
    if document.len() > MAX_PATCH_BYTES {
        return Err("patch too large".to_string());
    }
    let ops = parse(document)?;
    Ok(ops.into_iter().map(|op| op.path().to_string()).collect())
}

#[derive(Debug, PartialEq, Eq)]
enum Op {
    Update { path: String, hunks: Vec<Hunk> },
    Add { path: String, lines: Vec<String> },
    Delete { path: String },
}

impl Op {
    fn path(&self) -> &str {
        match self {
            Self::Update { path, .. } | Self::Add { path, .. } | Self::Delete { path } => path,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Hunk {
    /// Optional `@@` seek line. Not part of the replacement.
    change_context: Option<String>,
    old_lines: Vec<String>,
    new_lines: Vec<String>,
    is_end_of_file: bool,
}

fn parse(document: &str) -> Result<Vec<Op>, String> {
    let text = normalize_document(document);
    let mut lines = text.lines().peekable();
    match lines.next().map(str::trim) {
        Some(BEGIN) => {}
        _ => {
            return Err("invalid patch: first line must be '*** Begin Patch'".to_string());
        }
    }
    let mut ops = Vec::new();
    let mut hunk_count = 0usize;
    while let Some(raw) = lines.next() {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        if line.trim() == END {
            if lines.any(|extra| !extra.trim().is_empty()) {
                return Err("invalid patch: content after '*** End Patch'".to_string());
            }
            if ops.is_empty() {
                return Err("invalid patch: empty document".to_string());
            }
            return Ok(ops);
        }
        if ops.len() >= MAX_FILES {
            return Err("too many files".to_string());
        }
        if let Some(path) = line.strip_prefix(UPDATE) {
            let path = clean_path(path)?;
            let (hunks, added) = parse_update_hunks(&mut lines)?;
            hunk_count = hunk_count.saturating_add(added);
            if hunk_count > MAX_HUNKS {
                return Err("too many hunks".to_string());
            }
            if hunks.is_empty() {
                return Err(format!("invalid patch: empty update for {path}"));
            }
            ops.push(Op::Update { path, hunks });
            continue;
        }
        if let Some(path) = line.strip_prefix(ADD) {
            let path = clean_path(path)?;
            let content = parse_add_lines(&mut lines)?;
            ops.push(Op::Add {
                path,
                lines: content,
            });
            continue;
        }
        if let Some(path) = line.strip_prefix(DELETE) {
            let path = clean_path(path)?;
            ops.push(Op::Delete { path });
            continue;
        }
        return Err(format!(
            "invalid patch: expected file header, got '{}'",
            preview(line)
        ));
    }
    Err("invalid patch: missing '*** End Patch'".to_string())
}

fn normalize_document(document: &str) -> String {
    let mut text = document.trim();
    if let Some(rest) = text.strip_prefix("```") {
        let rest = rest
            .strip_prefix("text")
            .or_else(|| rest.strip_prefix("patch"))
            .or_else(|| rest.strip_prefix("diff"))
            .unwrap_or(rest);
        text = rest.trim_start_matches(['\r', '\n']).trim_end();
        if let Some(stripped) = text.strip_suffix("```") {
            text = stripped.trim_end();
        }
    }
    text.to_string()
}

fn clean_path(raw: &str) -> Result<String, String> {
    let path = raw.trim();
    if path.is_empty() || path.contains('\0') {
        return Err("invalid path".to_string());
    }
    Ok(path.to_string())
}

fn parse_update_hunks<'a, I>(
    lines: &mut std::iter::Peekable<I>,
) -> Result<(Vec<Hunk>, usize), String>
where
    I: Iterator<Item = &'a str>,
{
    let mut hunks = Vec::new();
    loop {
        while matches!(lines.peek().copied(), Some(next) if next.trim().is_empty()) {
            let _ = lines.next();
        }
        let Some(next) = lines.peek().copied() else {
            break;
        };
        if next.trim() == END
            || next.starts_with(UPDATE)
            || next.starts_with(ADD)
            || next.starts_with(DELETE)
        {
            break;
        }
        let mut change_context = None;
        if next.starts_with("@@") {
            let Some(header) = lines.next() else {
                return Err("invalid patch: truncated @@ header".to_string());
            };
            change_context = parse_at_header(header)?;
        } else if !is_body_line(next) {
            return Err(format!(
                "invalid patch: expected @@ or diff line, got '{}'",
                preview(next.trim())
            ));
        }

        let mut old_lines = Vec::new();
        let mut new_lines = Vec::new();
        let mut is_end_of_file = false;
        while let Some(body) = lines.peek().copied() {
            let trimmed = body.trim();
            if trimmed == END
                || body.starts_with("@@")
                || body.starts_with(UPDATE)
                || body.starts_with(ADD)
                || body.starts_with(DELETE)
            {
                break;
            }
            if trimmed == EOF_MARK {
                let _ = lines.next();
                is_end_of_file = true;
                break;
            }
            if trimmed.is_empty() {
                let _ = lines.next();
                old_lines.push(String::new());
                new_lines.push(String::new());
                continue;
            }
            let _ = lines.next();
            match body.chars().next() {
                Some(' ') => {
                    let text = body[1..].to_string();
                    old_lines.push(text.clone());
                    new_lines.push(text);
                }
                Some('-') => old_lines.push(body[1..].to_string()),
                Some('+') => new_lines.push(body[1..].to_string()),
                _ => {
                    return Err(format!(
                        "invalid patch: diff lines must start with space, '-', or '+'; got '{}'",
                        preview(body)
                    ));
                }
            }
        }
        if old_lines.is_empty() && new_lines.is_empty() && change_context.is_none() {
            return Err("invalid patch: empty hunk".to_string());
        }
        if old_lines.is_empty() && new_lines.is_empty() {
            return Err("invalid patch: @@ header with no change lines".to_string());
        }
        hunks.push(Hunk {
            change_context,
            old_lines,
            new_lines,
            is_end_of_file,
        });
    }
    let count = hunks.len();
    Ok((hunks, count))
}

#[cfg(test)]
mod tests;
