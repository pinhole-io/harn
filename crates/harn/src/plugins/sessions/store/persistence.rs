use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use super::error::SessionError;
use super::format::{
    Body, ConversationOrigin, ConversationVisibility, Entry, JsonLine, MAX_SESSION_BYTES,
    encode_cwd, entry_from_line, header_from_line, pending_from_line,
};
use super::session::{Persist, Session};

/// Metadata used to list conversations without exposing their entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConversationSummary {
    pub(crate) id: String,
    pub(crate) timestamp: String,
    pub(crate) updated_at: String,
    pub(crate) preview: String,
    pub(crate) cwd: String,
    pub(crate) leaf_id: Option<String>,
    pub(crate) entry_count: usize,
    pub(crate) visibility: ConversationVisibility,
    pub(crate) origin: ConversationOrigin,
    pub(crate) active_sub_agent_count: u32,
}

impl Session {
    /// Open the newest session for `cwd`, or start an empty one.
    ///
    /// A bad header starts a fresh session and leaves the file in place.
    pub(crate) fn resume(root: &Path, cwd: &str) -> Self {
        let dir = root.join(encode_cwd(cwd));
        let Some(path) = newest_jsonl(&dir) else {
            return Self::fresh(
                cwd,
                Persist::Disk {
                    root: root.to_path_buf(),
                },
            );
        };
        match load_file(&path) {
            Ok(mut session) => {
                session.persist = Persist::Disk {
                    root: root.to_path_buf(),
                };
                session
            }
            Err(LoadError::Header) => {
                tracing::warn!(path = %path.display(), "session header is invalid");
                Self::fresh(
                    cwd,
                    Persist::Disk {
                        root: root.to_path_buf(),
                    },
                )
            }
            Err(LoadError::Io(err)) => {
                tracing::warn!(path = %path.display(), error = %err, "session read failed");
                Self::fresh(
                    cwd,
                    Persist::Disk {
                        root: root.to_path_buf(),
                    },
                )
            }
        }
    }

    /// Load one conversation by its durable id.
    pub(crate) fn load_by_id(root: &Path, cwd: &str, id: &str) -> Option<Self> {
        if id.is_empty() {
            return None;
        }
        let dir = root.join(encode_cwd(cwd));
        let entries = fs::read_dir(dir).ok()?;
        for entry in entries {
            let entry = entry.ok()?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(mut session) = load_file(&path) else {
                continue;
            };
            if session.id() != id {
                continue;
            }
            session.persist = Persist::Disk {
                root: root.to_path_buf(),
            };
            return Some(session);
        }
        None
    }

    /// Delete one durable conversation by id.
    pub(crate) fn delete_by_id(root: &Path, cwd: &str, id: &str) -> Result<bool, SessionError> {
        let dir = root.join(encode_cwd(cwd));
        let Ok(entries) = fs::read_dir(dir) else {
            return Ok(false);
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(session) = load_file(&path) else {
                continue;
            };
            if session.id() != id {
                continue;
            }
            fs::remove_file(path).map_err(store_io)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// List durable conversations for one workspace.
    pub(crate) fn list_summaries(
        root: &Path,
        cwd: &str,
        include_internal: bool,
    ) -> Vec<ConversationSummary> {
        let dir = root.join(encode_cwd(cwd));
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut summaries = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(session) = load_file(&path) else {
                continue;
            };
            if !include_internal && session.visibility() == ConversationVisibility::Internal {
                continue;
            }
            summaries.push(ConversationSummary {
                id: session.id().to_string(),
                timestamp: session.created_at().to_string(),
                updated_at: session.updated_at().to_string(),
                preview: session.preview(),
                cwd: session.cwd().to_string(),
                leaf_id: session.leaf_id().map(str::to_string),
                entry_count: session.entries.len(),
                visibility: session.visibility(),
                origin: session.origin(),
                active_sub_agent_count: 0,
            });
        }
        summaries.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| right.id.cmp(&left.id))
        });
        summaries
    }

    pub(super) fn sync(&mut self, flush_all: bool, line: &str) -> Result<(), SessionError> {
        if matches!(self.persist, Persist::Memory) {
            return Ok(());
        }
        if self.file.is_some() {
            let path = self.file.clone();
            if let Some(path) = path {
                return append_line(&path, line);
            }
        }
        if !flush_all {
            return Ok(());
        }
        self.write_all()
    }

    pub(super) fn write_all(&mut self) -> Result<(), SessionError> {
        let Persist::Disk { root } = &self.persist else {
            return Ok(());
        };
        let root = root.clone();
        let dir = root.join(encode_cwd(&self.header.cwd));
        ensure_dir(&root)?;
        ensure_dir(&dir)?;
        let name = format!(
            "{}_{}.jsonl",
            file_stamp(&self.header.timestamp),
            self.header.id
        );
        let path = dir.join(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(store_io)?;
        let mut body = json_line(&self.header.to_line())?;
        body.push('\n');
        for entry in &self.entries {
            body.push_str(&json_line(&entry.to_line())?);
            body.push('\n');
        }
        for (id, pending) in &self.pending {
            body.push_str(&json_line(&super::format::pending_line(
                id,
                pending,
                &timestamp_now(),
            ))?);
            body.push('\n');
        }
        file.write_all(body.as_bytes()).map_err(store_io)?;
        file.flush().map_err(store_io)?;
        self.file = Some(path);
        Ok(())
    }
}

/// Sessions directory. `HARN_SESSION_DIR` replaces `$HARN_HOME/sessions`.
pub(crate) fn session_root() -> PathBuf {
    if let Ok(value) = std::env::var("HARN_SESSION_DIR") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    crate::prompting::harn_home().join("sessions")
}

pub(super) fn flushes(body: &Body) -> bool {
    matches!(
        body,
        Body::User { .. }
            | Body::Assistant { .. }
            | Body::Tool { .. }
            | Body::Compaction { .. }
            | Body::Branch { .. }
    )
}

pub(super) fn fresh_id(used: &HashMap<String, usize>) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let id = format!("{nanos:x}{n:x}");
        if !used.contains_key(&id) {
            return id;
        }
    }
}

pub(super) fn timestamp_now() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_utc(duration.as_secs(), duration.subsec_millis())
}

pub(crate) fn format_utc(secs: u64, millis: u32) -> String {
    let days = secs / 86_400;
    let tod = secs % 86_400;
    let hour = tod / 3_600;
    let minute = (tod % 3_600) / 60;
    let second = tod % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Howard Hinnant's `civil_from_days`. `days` counts from 1970-01-01.
fn civil_from_days(days: u64) -> (i32, u32, u32) {
    let z = days as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year as i32, month as u32, day as u32)
}

fn file_stamp(timestamp: &str) -> String {
    timestamp.replace([':', '.'], "-")
}

pub(super) fn json_line(line: &JsonLine) -> Result<String, SessionError> {
    serde_json::to_string(line).map_err(|err| {
        tracing::warn!(error = %err, "session encode failed");
        SessionError::Store
    })
}

pub(super) fn line_len(line: &JsonLine) -> Result<u64, SessionError> {
    let text = json_line(line)?;
    Ok((text.len() as u64).saturating_add(1))
}

pub(super) fn entries_len(entries: &[Entry]) -> Result<u64, SessionError> {
    let mut total = 0u64;
    for entry in entries {
        total = total.saturating_add(line_len(&entry.to_line())?);
    }
    Ok(total)
}

fn store_io(err: std::io::Error) -> SessionError {
    tracing::warn!(error = %err, "session file");
    SessionError::Store
}

fn ensure_dir(path: &Path) -> Result<(), SessionError> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent()
        && parent != path
    {
        ensure_dir(parent)?;
    }
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(store_io(err)),
    }
}

fn append_line(path: &Path, line: &str) -> Result<(), SessionError> {
    let mut file = OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(store_io)?;
    file.write_all(line.as_bytes()).map_err(store_io)?;
    file.write_all(b"\n").map_err(store_io)?;
    file.flush().map_err(store_io)?;
    Ok(())
}

enum LoadError {
    Header,
    Io(std::io::Error),
}

fn load_file(path: &Path) -> Result<Session, LoadError> {
    let text = fs::read_to_string(path).map_err(LoadError::Io)?;
    if text.len() as u64 > MAX_SESSION_BYTES {
        return Err(LoadError::Header);
    }
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return Err(LoadError::Header);
    };
    let header = match serde_json::from_str::<JsonLine>(first)
        .ok()
        .and_then(|line| header_from_line(line).ok())
    {
        Some(header) => header,
        None => return Err(LoadError::Header),
    };
    let mut session = Session {
        header,
        entries: Vec::new(),
        index: HashMap::new(),
        leaf_id: None,
        file: Some(path.to_path_buf()),
        bytes: fs::metadata(path)
            .map(|meta| meta.len())
            .unwrap_or(text.len() as u64),
        sealed: false,
        persist: Persist::Memory,
        pending: Vec::new(),
    };
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<JsonLine>(line) else {
            session.sealed = true;
            break;
        };
        if let Some((id, pending)) = pending_from_line(&parsed) {
            if let Some(pending) = pending {
                session.pending.push((id, pending));
            } else if let Some(index) = session
                .pending
                .iter()
                .position(|(pending_id, _)| pending_id == &id)
            {
                session.pending.remove(index);
            }
            continue;
        }
        let Ok(entry) = entry_from_line(parsed) else {
            session.sealed = true;
            break;
        };
        if session.index.contains_key(&entry.id) {
            session.sealed = true;
            break;
        }
        session
            .index
            .insert(entry.id.clone(), session.entries.len());
        session.leaf_id = Some(entry.id.clone());
        session.entries.push(entry);
    }
    Ok(session)
}

fn newest_jsonl(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let replace = match &best {
            Some((time, previous)) => {
                modified > *time || (modified == *time && path.file_name() > previous.file_name())
            }
            None => true,
        };
        if replace {
            best = Some((modified, path));
        }
    }
    best.map(|(_, path)| path)
}
