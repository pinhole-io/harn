use super::path_host::{delete_path, path_exists, read_host, write_path};
use super::*;

/// Parse `@@` / `@@ header` / unified `@@ -n,m +n,m @@ header`.
pub(super) fn parse_at_header(line: &str) -> Result<Option<String>, String> {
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
pub(super) fn strip_unified_range(rest: &str) -> Option<&str> {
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

pub(super) fn strip_signed_count(input: &str, sign: char) -> Option<&str> {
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

pub(super) fn is_body_line(line: &str) -> bool {
    matches!(line.chars().next(), Some(' ' | '-' | '+')) || line.trim().is_empty()
}

pub(super) fn parse_add_lines<'a, I>(
    lines: &mut std::iter::Peekable<I>,
) -> Result<Vec<String>, String>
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

pub(super) enum Planned {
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

pub(super) fn remember_target(seen: &mut Vec<PathBuf>, path: &Path) -> Result<(), String> {
    if seen.iter().any(|seen| seen == path) {
        return Err("duplicate path".to_string());
    }
    seen.push(path.to_path_buf());
    Ok(())
}

pub(super) async fn plan(
    root: &Path,
    ops: &[Op],
    sandbox: harn_sandbox::SandboxType,
) -> Result<Vec<Planned>, String> {
    let mut planned = Vec::with_capacity(ops.len());
    let mut seen = Vec::with_capacity(ops.len());
    for op in ops {
        let raw = op.path().to_string();
        let root_buf = root.to_path_buf();
        let resolved = super::super::file::blocking_io(move || {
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

pub(super) async fn commit(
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

pub(super) async fn rollback(root: &Path, done: &[Planned], sandbox: harn_sandbox::SandboxType) {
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

pub(super) fn apply_hunks(text: &str, hunks: &[Hunk], display: &str) -> Result<String, String> {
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

pub(super) fn trim_trailing_empty<'a>(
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

pub(super) fn seek_sequence(
    lines: &[String],
    pattern: &[String],
    start: usize,
    eof: bool,
) -> Option<usize> {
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
pub(super) enum MatchMode {
    Exact,
    TrimEnd,
    Trim,
}

pub(super) fn window_matches(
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

pub(super) fn split_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    if text.ends_with('\n') {
        let _ = lines.pop();
    }
    lines
}

pub(super) fn display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_string()
}

pub(super) fn preview(text: &str) -> String {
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

pub(super) async fn read_existing(
    path: &Path,
    sandbox: harn_sandbox::SandboxType,
) -> Result<String, String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let path = path.to_path_buf();
            super::super::file::blocking_io(move || read_host(&path)).await
        }
        harn_sandbox::SandboxType::Bubblewrap => Ok(harn_sandbox::read_all(path).await?),
        harn_sandbox::SandboxType::Host => Err(harn_sandbox::SandboxError::Unavailable.into()),
    }
}
