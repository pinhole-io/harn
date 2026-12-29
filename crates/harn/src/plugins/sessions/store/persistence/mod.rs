use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use super::error::SessionError;
use super::format::{
    Body, ConversationOrigin, ConversationVisibility, Entry, JsonLine, MAX_SESSION_BYTES,
    encode_cwd, entry_from_line, header_from_line, pending_from_line, valid_store_id,
};
use super::session::{Persist, Session};

mod dir;
mod summary;

use dir::load_file;
use summary::{list_record, read_summary, summary_of};

const MAX_LIST_BYTES: u64 = 64 * 1024;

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

#[derive(Clone)]
pub(crate) struct PendingDisk {
    pub(crate) body: DiskBody,
    pub(crate) list_path: Option<PathBuf>,
    pub(crate) list_body: Option<String>,
    pub(crate) rollback_leaf: Option<String>,
    pub(crate) rollback_pending: Option<String>,
    pub(crate) byte_delta: u64,
    pub(crate) created_file: bool,
}

impl PendingDisk {
    pub(crate) fn rollback(&self) -> DiskRollback {
        DiskRollback {
            rollback_leaf: self.rollback_leaf.clone(),
            rollback_pending: self.rollback_pending.clone(),
            byte_delta: self.byte_delta,
            created_file: self.created_file,
        }
    }
}

pub(crate) struct DiskRollback {
    pub(crate) rollback_leaf: Option<String>,
    pub(crate) rollback_pending: Option<String>,
    pub(crate) byte_delta: u64,
    pub(crate) created_file: bool,
}

#[derive(Clone)]
pub(crate) enum DiskBody {
    Append { path: PathBuf, line: String },
    Create { path: PathBuf, body: String },
}

impl DiskBody {
    fn path(&self) -> &Path {
        match self {
            Self::Append { path, .. } | Self::Create { path, .. } => path,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct ListRecord {
    id: String,
    timestamp: String,
    updated_at: String,
    preview: String,
    cwd: String,
    leaf_id: Option<String>,
    entry_count: usize,
    visibility: String,
    origin: String,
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
            | Body::Failure { .. }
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
fn summaries_in(dir: &Path, include_internal: bool) -> Vec<ConversationSummary> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut summaries = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(id) = session_id_from_path(&path) else {
            continue;
        };
        let list_path = dir.join(format!("{id}.list"));
        if let Some(summary) = read_summary(&list_path) {
            if include_internal || summary.visibility == ConversationVisibility::User {
                summaries.push(summary);
            }
            continue;
        }
        let Ok(session) = load_file(&path) else {
            continue;
        };
        if !include_internal && session.visibility() == ConversationVisibility::Internal {
            continue;
        }
        let summary = summary_of(&session);
        if let Ok(body) = serde_json::to_string(&list_record(&session)) {
            let _ = write_list(&list_path, &body);
        }
        summaries.push(summary);
    }
    summaries
}

fn sort_summaries(summaries: &mut [ConversationSummary]) {
    summaries.sort_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| right.id.cmp(&left.id))
    });
}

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

pub(crate) fn apply_pending_disk(pending: PendingDisk) -> Result<(), SessionError> {
    match pending.body {
        DiskBody::Append { path, line } => append_line(&path, &line)?,
        DiskBody::Create { path, body } => {
            if let Some(parent) = path.parent() {
                ensure_dir(parent)?;
            }
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(store_io)?;
            file.write_all(body.as_bytes()).map_err(store_io)?;
            file.flush().map_err(store_io)?;
        }
    }
    if let (Some(path), Some(body)) = (pending.list_path, pending.list_body)
        && write_list(&path, &body).is_err()
    {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

fn write_list(path: &Path, body: &str) -> Result<(), SessionError> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let temp = unique_temp_path(path);
    let write_result = (|| -> Result<(), std::io::Error> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(body.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(store_io(error));
    }
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(store_io(error));
    }
    Ok(())
}

fn unique_temp_path(path: &Path) -> PathBuf {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);
    let token = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let name = format!(".list-{}-{token}.tmp", std::process::id());
    match path.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

enum ReadCapError {
    Io(std::io::Error),
    TooLarge,
}

fn read_capped(path: &Path, max_bytes: u64) -> Result<String, ReadCapError> {
    let metadata = fs::metadata(path).map_err(ReadCapError::Io)?;
    if metadata.len() > max_bytes {
        return Err(ReadCapError::TooLarge);
    }
    let file = fs::File::open(path).map_err(ReadCapError::Io)?;
    let mut reader = file.take(max_bytes.saturating_add(1));
    let mut buffer = Vec::new();
    reader.read_to_end(&mut buffer).map_err(ReadCapError::Io)?;
    if buffer.len() as u64 > max_bytes {
        return Err(ReadCapError::TooLarge);
    }
    String::from_utf8(buffer).map_err(|_| ReadCapError::TooLarge)
}

fn session_id_from_path(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(".jsonl")?;
    let (_, id) = stem.rsplit_once('_')?;
    valid_store_id(id).then(|| id.to_string())
}
