//! In-process `apply_patch` for workspace files.
//!
//! Grammar matches the Codex apply_patch shape: `@@` headers seek, then
//! ` `/`-`/`+` lines replace. Matching searches forward from the last hit.

use std::path::{Path, PathBuf};

use super::file::{MAX_FILE_BYTES, required_str};
use super::path;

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

/// Parse `@@` / `@@ header` / unified `@@ -n,m +n,m @@ header`.
fn parse_at_header(line: &str) -> Result<Option<String>, String> {
    let Some(rest) = line.strip_prefix("@@") else {
        return Err("invalid patch: expected @@".to_string());
    };
    let rest = rest.trim_start();
    if rest.is_empty() {
        return Ok(None);
    }
    if let Some(after_range) = strip_unified_range(rest) {
        let after = after_range.trim();
        if after.is_empty() {
            Ok(None)
        } else {
            Ok(Some(after.to_string()))
        }
    } else {
        Ok(Some(rest.to_string()))
    }
}

/// If `rest` starts with a unified-diff range (`-N,M +N,M`), return the suffix.
fn strip_unified_range(rest: &str) -> Option<&str> {
    let after_old = strip_signed_count(rest.trim_start(), '-')?;
    let after_old = after_old.trim_start();
    let after_new = strip_signed_count(after_old, '+')?;
    let after_new = after_new.trim_start();
    if let Some(more) = after_new.strip_prefix("@@") {
        Some(more.trim_start())
    } else {
        Some(after_new)
    }
}

fn strip_signed_count(input: &str, sign: char) -> Option<&str> {
    let rest = input.strip_prefix(sign)?;
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let mut rest = &rest[digits..];
    if let Some(after_comma) = rest.strip_prefix(',') {
        let more = after_comma
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .count();
        if more == 0 {
            return None;
        }
        rest = &after_comma[more..];
    }
    Some(rest)
}

fn is_body_line(line: &str) -> bool {
    matches!(line.chars().next(), Some(' ' | '-' | '+')) || line.trim().is_empty()
}

fn parse_add_lines<'a, I>(lines: &mut std::iter::Peekable<I>) -> Result<Vec<String>, String>
where
    I: Iterator<Item = &'a str>,
{
    let mut content = Vec::new();
    while let Some(next) = lines.peek().copied() {
        if next.trim() == END
            || next.starts_with(UPDATE)
            || next.starts_with(ADD)
            || next.starts_with(DELETE)
        {
            break;
        }
        if next.trim().is_empty() {
            let _ = lines.next();
            content.push(String::new());
            continue;
        }
        let _ = lines.next();
        let Some(rest) = next.strip_prefix('+') else {
            return Err(format!(
                "invalid patch: add-file lines must start with '+'; got '{}'",
                preview(next)
            ));
        };
        content.push(rest.to_string());
    }
    Ok(content)
}

enum Planned {
    Update {
        path: PathBuf,
        before: String,
        after: String,
    },
    Add {
        path: PathBuf,
        content: String,
    },
    Delete {
        path: PathBuf,
        before: String,
    },
}

fn remember_target(seen: &mut Vec<PathBuf>, path: &Path) -> Result<(), String> {
    if seen.iter().any(|seen| seen == path) {
        return Err("duplicate path".to_string());
    }
    seen.push(path.to_path_buf());
    Ok(())
}

async fn plan(
    root: &Path,
    ops: &[Op],
    sandbox: harn_sandbox::SandboxType,
) -> Result<Vec<Planned>, String> {
    let mut planned = Vec::with_capacity(ops.len());
    let mut seen = Vec::with_capacity(ops.len());
    for op in ops {
        let raw = op.path().to_string();
        let root_buf = root.to_path_buf();
        let resolved = super::file::blocking_io(move || {
            path::resolve_mutable(&root_buf, &raw).map_err(ToString::to_string)
        })
        .await?;
        remember_target(&mut seen, &resolved)?;
        match op {
            Op::Update { hunks, .. } => {
                let before = read_existing(&resolved, sandbox).await?;
                let after = apply_hunks(&before, hunks, &display_name(op.path()))?;
                if after.len() > MAX_FILE_BYTES as usize {
                    return Err("file too large".to_string());
                }
                planned.push(Planned::Update {
                    path: resolved,
                    before,
                    after,
                });
            }
            Op::Add { lines, .. } => {
                if path_exists(&resolved, sandbox).await? {
                    return Err("already exists".to_string());
                }
                let mut content = lines.join("\n");
                if !lines.is_empty() {
                    content.push('\n');
                }
                if content.len() > MAX_FILE_BYTES as usize {
                    return Err("file too large".to_string());
                }
                planned.push(Planned::Add {
                    path: resolved,
                    content,
                });
            }
            Op::Delete { .. } => {
                let before = read_existing(&resolved, sandbox).await?;
                planned.push(Planned::Delete {
                    path: resolved,
                    before,
                });
            }
        }
    }
    Ok(planned)
}

async fn commit(
    root: &Path,
    planned: Vec<Planned>,
    sandbox: harn_sandbox::SandboxType,
) -> Result<(), String> {
    let mut done: Vec<Planned> = Vec::new();
    for step in planned {
        let result = match &step {
            Planned::Update { path, after, .. } => {
                write_path(root, path, after, false, sandbox).await
            }
            Planned::Add { path, content, .. } => {
                write_path(root, path, content, true, sandbox).await
            }
            Planned::Delete { path, .. } => delete_path(path, sandbox).await,
        };
        if let Err(error) = result {
            rollback(root, &done, sandbox).await;
            return Err(error);
        }
        done.push(step);
    }
    Ok(())
}

async fn rollback(root: &Path, done: &[Planned], sandbox: harn_sandbox::SandboxType) {
    for step in done.iter().rev() {
        let _ = match step {
            Planned::Update { path, before, .. } => {
                write_path(root, path, before, false, sandbox).await
            }
            Planned::Add { path, .. } => delete_path(path, sandbox).await,
            Planned::Delete { path, before, .. } => {
                write_path(root, path, before, true, sandbox).await
            }
        };
    }
}

fn apply_hunks(text: &str, hunks: &[Hunk], display: &str) -> Result<String, String> {
    let mut lines = split_lines(text);
    let ends_with_newline = text.ends_with('\n') || text.is_empty();
    let mut cursor = 0usize;
    for (index, hunk) in hunks.iter().enumerate() {
        let hunk_no = index + 1;
        if let Some(ctx) = &hunk.change_context {
            let Some(idx) = seek_sequence(&lines, std::slice::from_ref(ctx), cursor, false) else {
                return Err(format!(
                    "patch hunk {hunk_no} in {display} did not match context '{}'",
                    preview(ctx)
                ));
            };
            cursor = idx + 1;
        }

        if hunk.old_lines.is_empty() {
            let at = lines.len();
            lines.splice(at..at, hunk.new_lines.iter().cloned());
            cursor = at + hunk.new_lines.len();
            continue;
        }

        let (pattern, new_slice) = trim_trailing_empty(&hunk.old_lines, &hunk.new_lines);
        let Some(start) = seek_sequence(&lines, pattern, cursor, hunk.is_end_of_file) else {
            return Err(format!(
                "patch hunk {hunk_no} in {display} did not match; expected '{}'",
                preview(&pattern.join("\n"))
            ));
        };
        let end = start + pattern.len();
        lines.splice(start..end, new_slice.iter().cloned());
        cursor = start + new_slice.len();
    }
    let mut out = lines.join("\n");
    if ends_with_newline && !out.is_empty() {
        out.push('\n');
    }
    Ok(out)
}

fn trim_trailing_empty<'a>(
    old_lines: &'a [String],
    new_lines: &'a [String],
) -> (&'a [String], &'a [String]) {
    if old_lines.last().is_some_and(String::is_empty) {
        let old = &old_lines[..old_lines.len() - 1];
        let new = if new_lines.last().is_some_and(String::is_empty) {
            &new_lines[..new_lines.len() - 1]
        } else {
            new_lines
        };
        (old, new)
    } else {
        (old_lines, new_lines)
    }
}

fn seek_sequence(lines: &[String], pattern: &[String], start: usize, eof: bool) -> Option<usize> {
    if pattern.is_empty() {
        return Some(start.min(lines.len()));
    }
    if pattern.len() > lines.len() {
        return None;
    }
    let search_start = if eof && lines.len() >= pattern.len() {
        (lines.len() - pattern.len()).max(start)
    } else {
        start
    };
    let last = lines.len() - pattern.len();
    if search_start > last {
        return None;
    }

    (search_start..=last)
        .find(|&i| window_matches(lines, i, pattern, MatchMode::Exact))
        .or_else(|| {
            (search_start..=last).find(|&i| window_matches(lines, i, pattern, MatchMode::TrimEnd))
        })
        .or_else(|| {
            (search_start..=last).find(|&i| window_matches(lines, i, pattern, MatchMode::Trim))
        })
}

#[derive(Clone, Copy)]
enum MatchMode {
    Exact,
    TrimEnd,
    Trim,
}

fn window_matches(
    file_lines: &[String],
    start: usize,
    pattern: &[String],
    mode: MatchMode,
) -> bool {
    pattern.iter().enumerate().all(|(offset, expected)| {
        let actual = &file_lines[start + offset];
        match mode {
            MatchMode::Exact => actual == expected,
            MatchMode::TrimEnd => actual.trim_end() == expected.trim_end(),
            MatchMode::Trim => actual.trim() == expected.trim(),
        }
    })
}

fn split_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    if text.ends_with('\n') {
        let _ = lines.pop();
    }
    lines
}

fn display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_string()
}

fn preview(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c == '\n' { '↵' } else { c })
        .collect();
    if flat.chars().count() <= PREVIEW_CHARS {
        flat
    } else {
        let truncated: String = flat.chars().take(PREVIEW_CHARS).collect();
        format!("{truncated}…")
    }
}

async fn read_existing(path: &Path, sandbox: harn_sandbox::SandboxType) -> Result<String, String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let path = path.to_path_buf();
            super::file::blocking_io(move || read_host(&path)).await
        }
        harn_sandbox::SandboxType::Bubblewrap => Ok(harn_sandbox::read_all(path).await?),
        harn_sandbox::SandboxType::Host => Err(harn_sandbox::SandboxError::Unavailable.into()),
    }
}

async fn path_exists(path: &Path, sandbox: harn_sandbox::SandboxType) -> Result<bool, String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let path = path.to_path_buf();
            super::file::blocking_io(move || Ok(path.exists())).await
        }
        harn_sandbox::SandboxType::Host => Err(harn_sandbox::SandboxError::Unavailable.into()),
        harn_sandbox::SandboxType::Bubblewrap => match harn_sandbox::read_all(path).await {
            Ok(_) => Ok(true),
            Err(harn_sandbox::SandboxError::NotFound) => Ok(false),
            Err(harn_sandbox::SandboxError::NotAFile) => Ok(true),
            Err(error) => Err(error.into()),
        },
    }
}

async fn write_path(
    root: &Path,
    path: &Path,
    content: &str,
    create_only: bool,
    sandbox: harn_sandbox::SandboxType,
) -> Result<(), String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let root = root.to_path_buf();
            let path = path.to_path_buf();
            let content = content.to_string();
            super::file::blocking_io(move || write_host(&root, &path, &content, create_only)).await
        }
        harn_sandbox::SandboxType::Bubblewrap if create_only => {
            harn_sandbox::create(path, content).await?;
            Ok(())
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            harn_sandbox::write(path, content).await?;
            Ok(())
        }
        harn_sandbox::SandboxType::Host => Err(harn_sandbox::SandboxError::Unavailable.into()),
    }
}

async fn delete_path(path: &Path, sandbox: harn_sandbox::SandboxType) -> Result<(), String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let path = path.to_path_buf();
            super::file::blocking_io(move || {
                let meta = std::fs::metadata(&path).map_err(io_message)?;
                if !meta.is_file() {
                    return Err("not a file".to_string());
                }
                std::fs::remove_file(&path).map_err(io_message)
            })
            .await
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            harn_sandbox::delete(path).await?;
            Ok(())
        }
        harn_sandbox::SandboxType::Host => Err(harn_sandbox::SandboxError::Unavailable.into()),
    }
}

fn read_host(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(io_message)?;
    if !meta.is_file() {
        return Err("not a file".to_string());
    }
    std::fs::read_to_string(path).map_err(io_message)
}

fn write_host(root: &Path, path: &Path, content: &str, create_only: bool) -> Result<(), String> {
    let root = root
        .canonicalize()
        .map_err(|_| "invalid path".to_string())?;
    let raw = path.to_str().ok_or_else(|| "invalid path".to_string())?;
    let path = path::contain(&root, raw).map_err(ToString::to_string)?;
    if path == root || !inside_workspace(&root, &path) {
        return Err("path rejected".to_string());
    }
    let parent = path.parent().ok_or_else(|| "path rejected".to_string())?;
    if !inside_workspace(&root, parent) {
        return Err("path rejected".to_string());
    }
    std::fs::create_dir_all(parent).map_err(io_message)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if create_only {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    let mut file = options.open(&path).map_err(io_message)?;
    std::io::Write::write_all(&mut file, content.as_bytes()).map_err(io_message)
}

/// `true` when `path` is `root` or a path under `root` with no `..` component.
fn inside_workspace(root: &Path, path: &Path) -> bool {
    if path
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return false;
    }
    path.starts_with(root)
}

fn io_message(err: std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => "not found".to_string(),
        std::io::ErrorKind::AlreadyExists => "already exists".to_string(),
        _ => crate::fault::safe_error(&err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_update_add_and_delete() {
        let document = "\
*** Begin Patch
*** Update File: src/a.rs
@@
 fn a() {
-    old();
+    new();
 }
*** Add File: src/b.rs
+hello
*** Delete File: src/c.rs
*** End Patch
";
        let ops = match parse(document) {
            Ok(ops) => ops,
            Err(error) => panic!("{error:?}"),
        };
        assert_eq!(ops.len(), 3);
        match &ops[0] {
            Op::Update { path, hunks } => {
                assert_eq!(path, "src/a.rs");
                assert_eq!(hunks.len(), 1);
                assert_eq!(hunks[0].change_context, None);
                assert_eq!(hunks[0].old_lines, vec!["fn a() {", "    old();", "}"]);
                assert_eq!(hunks[0].new_lines, vec!["fn a() {", "    new();", "}"]);
            }
            _ => panic!("update"),
        }
        match &ops[1] {
            Op::Add { path, lines } => {
                assert_eq!(path, "src/b.rs");
                assert_eq!(lines, &["hello".to_string()]);
            }
            _ => panic!("add"),
        }
        match &ops[2] {
            Op::Delete { path } => assert_eq!(path, "src/c.rs"),
            _ => panic!("delete"),
        }
    }

    #[test]
    fn parses_hunk_without_at_header() {
        let document = "\
*** Begin Patch
*** Update File: note.txt
 hello
-world
+there
*** End Patch
";
        let ops = parse(document).unwrap_or_else(|error| panic!("parse: {error:?}"));
        match &ops[0] {
            Op::Update { hunks, .. } => {
                assert_eq!(hunks[0].change_context, None);
                assert_eq!(hunks[0].old_lines, vec!["hello", "world"]);
                assert_eq!(hunks[0].new_lines, vec!["hello", "there"]);
            }
            _ => panic!("update"),
        }
    }

    #[test]
    fn strips_unified_diff_at_range() {
        let document = "\
*** Begin Patch
*** Update File: note.txt
@@ -1,2 +1,2 @@
 hello
-world
+there
*** End Patch
";
        let ops = parse(document).unwrap_or_else(|error| panic!("parse: {error:?}"));
        match &ops[0] {
            Op::Update { hunks, .. } => {
                assert_eq!(hunks[0].change_context, None);
                assert_eq!(hunks[0].old_lines, vec!["hello", "world"]);
            }
            _ => panic!("update"),
        }
    }

    #[test]
    fn at_header_seeks_then_replaces() {
        let hunk = Hunk {
            change_context: Some("class Foo".to_string()),
            old_lines: vec!["    a".to_string()],
            new_lines: vec!["    z".to_string()],
            is_end_of_file: false,
        };
        let out = apply_hunks("class Foo\n    a\n    b\n", &[hunk], "x.php")
            .unwrap_or_else(|error| panic!("apply: {error:?}"));
        assert_eq!(out, "class Foo\n    z\n    b\n");
    }

    #[test]
    fn applies_exact_and_trailing_whitespace() {
        let hunk = Hunk {
            change_context: None,
            old_lines: vec!["alpha".to_string(), "beta".to_string()],
            new_lines: vec!["alpha".to_string(), "gamma".to_string()],
            is_end_of_file: false,
        };
        let exact = apply_hunks("alpha\nbeta\n", &[hunk], "note.txt")
            .unwrap_or_else(|error| panic!("exact: {error:?}"));
        assert_eq!(exact, "alpha\ngamma\n");

        let soft = Hunk {
            change_context: None,
            old_lines: vec!["alpha".to_string(), "beta".to_string()],
            new_lines: vec!["alpha".to_string(), "gamma".to_string()],
            is_end_of_file: false,
        };
        let trimmed = apply_hunks("alpha  \nbeta\t\n", &[soft], "note.txt")
            .unwrap_or_else(|error| panic!("trim: {error:?}"));
        assert_eq!(trimmed, "alpha\ngamma\n");
    }

    #[test]
    fn replaces_first_match_when_repeated() {
        let hunk = Hunk {
            change_context: None,
            old_lines: vec!["a".to_string()],
            new_lines: vec!["b".to_string()],
            is_end_of_file: false,
        };
        let out = apply_hunks("a\nx\na\n", &[hunk], "note.txt")
            .unwrap_or_else(|error| panic!("first: {error:?}"));
        assert_eq!(out, "b\nx\na\n");
    }

    #[test]
    fn trims_document_and_fences() {
        let document = "\
```text
*** Begin Patch
*** Update File: a.php
@@
-a
+b
*** End Patch
```
";
        let paths = header_paths(document).unwrap_or_else(|error| panic!("paths: {error:?}"));
        assert_eq!(paths, vec!["a.php".to_string()]);
    }

    #[test]
    fn header_paths_list_files() {
        let paths =
            header_paths("*** Begin Patch\n*** Update File: a.php\n@@\n-a\n+b\n*** End Patch\n")
                .unwrap_or_else(|error| panic!("paths: {error:?}"));
        assert_eq!(paths, vec!["a.php".to_string()]);
    }

    #[test]
    fn mismatch_error_includes_expected_preview() {
        let hunk = Hunk {
            change_context: None,
            old_lines: vec!["missing".to_string()],
            new_lines: vec!["x".to_string()],
            is_end_of_file: false,
        };
        let error =
            apply_hunks("a\n", &[hunk], "note.txt").map_or_else(|error| error, |_| panic!("miss"));
        assert!(
            error.contains("did not match; expected 'missing'"),
            "{error}"
        );
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap_or_else(|error| panic!("root: {error:?}"));
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn plan_rejects_a_duplicate_target() {
        let root = TempDir::new("harn-patch-dup");
        std::fs::write(root.0.join("note.txt"), "a\n")
            .unwrap_or_else(|error| panic!("fixture: {error:?}"));
        let document = "\
*** Begin Patch
*** Update File: note.txt
@@
-a
+b
*** Update File: ./note.txt
@@
-a
+c
*** End Patch
";
        let error = apply(
            &root.0,
            &serde_json::json!({ "patch": document }),
            harn_sandbox::SandboxType::Off,
        )
        .await
        .map_or_else(|error| error, |_| panic!("duplicate"));
        assert_eq!(error, "duplicate path");
        assert_eq!(
            std::fs::read_to_string(root.0.join("note.txt"))
                .unwrap_or_else(|error| panic!("read: {error:?}")),
            "a\n"
        );
    }

    #[tokio::test]
    async fn apply_add_creates_missing_parent_directories() {
        let root = TempDir::new("harn-patch-add");
        let document = "\
*** Begin Patch
*** Add File: nested/dir/note.txt
+hello
*** End Patch
";
        let value = apply(
            &root.0,
            &serde_json::json!({ "patch": document }),
            harn_sandbox::SandboxType::Off,
        )
        .await
        .unwrap_or_else(|error| panic!("apply: {error:?}"));
        assert_eq!(value.get("ok").and_then(|ok| ok.as_bool()), Some(true));
        assert_eq!(
            std::fs::read_to_string(root.0.join("nested/dir/note.txt"))
                .unwrap_or_else(|error| panic!("read: {error:?}")),
            "hello\n"
        );
    }

    #[test]
    fn write_host_rejects_a_parent_outside_the_workspace() {
        let root = TempDir::new("harn-patch-parent");
        let outside = TempDir::new("harn-patch-outside");
        let nested = root.0.join("nested/dir/note.txt");
        write_host(&root.0, &nested, "hello\n", true)
            .unwrap_or_else(|error| panic!("create: {error:?}"));
        assert_eq!(
            std::fs::read_to_string(&nested).unwrap_or_else(|error| panic!("read: {error:?}")),
            "hello\n"
        );

        let secret = outside.0.join("nested/secret.txt");
        let outside_error = write_host(&root.0, &secret, "nope\n", true)
            .map_or_else(|error| error, |_| panic!("outside"));
        assert_eq!(outside_error, "path rejected");
        assert!(!outside.0.join("nested").exists());

        let name = outside
            .0
            .file_name()
            .unwrap_or_else(|| panic!("name"))
            .to_os_string();
        let sneaky = root.0.join("..").join(name).join("made").join("file.txt");
        let escape_error = write_host(&root.0, &sneaky, "nope\n", true)
            .map_or_else(|error| error, |_| panic!("escape"));
        assert_eq!(escape_error, "path rejected");
        assert!(!outside.0.join("made").exists());
        assert!(!sneaky.exists());
    }
}
