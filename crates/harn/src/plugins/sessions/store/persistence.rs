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
        if !valid_store_id(id) {
            return None;
        }
        Self::load_in_dir(&root.join(encode_cwd(cwd)), root, id)
    }

    /// Load one conversation when its workspace differs from the server workspace.
    pub(crate) fn load_any(root: &Path, id: &str) -> Option<Self> {
        if !valid_store_id(id) {
            return None;
        }
        let entries = fs::read_dir(root).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && let Some(session) = Self::load_in_dir(&path, root, id)
            {
                return Some(session);
            }
        }
        None
    }

    fn load_in_dir(dir: &Path, root: &Path, id: &str) -> Option<Self> {
        if !valid_store_id(id) {
            return None;
        }
        let entries = fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if session_id_from_path(&path).as_deref() != Some(id) {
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
        if !valid_store_id(id) {
            return Ok(false);
        }
        Self::delete_in_dir(&root.join(encode_cwd(cwd)), id)
    }

    /// Delete one conversation when its workspace differs from the server workspace.
    pub(crate) fn delete_any(root: &Path, id: &str) -> Result<bool, SessionError> {
        if !valid_store_id(id) {
            return Ok(false);
        }
        let Ok(entries) = fs::read_dir(root) else {
            return Ok(false);
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && Self::delete_in_dir(&path, id)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn delete_in_dir(dir: &Path, id: &str) -> Result<bool, SessionError> {
        if !valid_store_id(id) {
            return Ok(false);
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return Ok(false);
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if session_id_from_path(&path).as_deref() != Some(id) {
                continue;
            }
            fs::remove_file(&path).map_err(store_io)?;
            let list = path.with_file_name(format!("{id}.list"));
            if list.is_file() {
                fs::remove_file(list).map_err(store_io)?;
            }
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
        let mut summaries = summaries_in(&root.join(encode_cwd(cwd)), include_internal);
        sort_summaries(&mut summaries);
        summaries
    }

    /// User conversations in every workspace.
    pub(crate) fn list_user_summaries(root: &Path) -> Vec<ConversationSummary> {
        let Ok(entries) = fs::read_dir(root) else {
            return Vec::new();
        };
        let mut summaries = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                summaries.extend(summaries_in(&path, false));
            }
        }
        sort_summaries(&mut summaries);
        summaries
    }

    pub(super) fn sync(&mut self, flush_all: bool, line: &str) -> Result<(), SessionError> {
        if matches!(self.persist, Persist::Memory) {
            return Ok(());
        }
        if self.disk_busy {
            return Err(SessionError::Store);
        }
        if self.file.is_some() || self.pending_disk.is_some() {
            return self.stage_append(line);
        }
        if !flush_all {
            return Ok(());
        }
        self.write_all()
    }

    pub(super) fn write_all(&mut self) -> Result<(), SessionError> {
        if matches!(self.persist, Persist::Memory) {
            return Ok(());
        }
        if self.disk_busy {
            return Err(SessionError::Store);
        }
        let path = self.session_path()?;
        let body = self.snapshot_body()?;
        let created_file = self.file.is_none();
        self.dispatch(PendingDisk {
            body: DiskBody::Create { path, body },
            list_path: None,
            list_body: None,
            rollback_leaf: None,
            rollback_pending: None,
            byte_delta: 0,
            created_file,
        })
    }

    pub(super) fn note_leaf_rollback(&mut self, id: &str, extra: u64) {
        let Some(pending) = &mut self.pending_disk else {
            return;
        };
        pending.rollback_leaf = Some(id.to_string());
        pending.byte_delta = pending.byte_delta.saturating_add(extra);
    }

    pub(super) fn note_pending_rollback(&mut self, id: &str, extra: u64) {
        let Some(pending) = &mut self.pending_disk else {
            return;
        };
        pending.rollback_pending = Some(id.to_string());
        pending.byte_delta = pending.byte_delta.saturating_add(extra);
    }

    pub(super) fn refresh_list(&mut self) -> Result<(), SessionError> {
        let Some((path, body)) = self.list_pair() else {
            return Ok(());
        };
        if let Some(pending) = &mut self.pending_disk {
            pending.list_path = Some(path);
            pending.list_body = Some(body);
            return Ok(());
        }
        if self.defer_disk {
            return Ok(());
        }
        write_list(&path, &body)
    }

    pub(crate) fn take_pending_disk(&mut self) -> Option<PendingDisk> {
        let pending = self.pending_disk.take()?;
        self.disk_busy = true;
        Some(pending)
    }

    pub(crate) fn finish_disk(&mut self) {
        self.disk_busy = false;
    }

    pub(crate) fn rollback_disk(&mut self, pending: &DiskRollback) {
        self.bytes = self.bytes.saturating_sub(pending.byte_delta);
        if pending.created_file {
            self.file = None;
        }
        if let Some(id) = &pending.rollback_leaf
            && self.leaf_id.as_deref() == Some(id.as_str())
        {
            self.entries.pop();
            self.index.remove(id);
            self.leaf_id = self.entries.last().map(|entry| entry.id.clone());
        }
        if let Some(id) = &pending.rollback_pending {
            self.pending.retain(|(pending_id, _)| pending_id != id);
        }
    }

    fn stage_append(&mut self, line: &str) -> Result<(), SessionError> {
        if let Some(pending) = &mut self.pending_disk {
            match &mut pending.body {
                DiskBody::Create { body, .. } => {
                    body.push_str(line);
                    body.push('\n');
                }
                DiskBody::Append { line: existing, .. } => {
                    existing.push('\n');
                    existing.push_str(line);
                }
            }
            self.attach_list();
            return Ok(());
        }
        let Some(path) = self.file.clone() else {
            return Err(SessionError::Store);
        };
        self.dispatch(PendingDisk {
            body: DiskBody::Append {
                path,
                line: line.to_string(),
            },
            list_path: None,
            list_body: None,
            rollback_leaf: None,
            rollback_pending: None,
            byte_delta: 0,
            created_file: false,
        })
    }

    fn dispatch(&mut self, mut pending: PendingDisk) -> Result<(), SessionError> {
        if let Some((path, body)) = self.list_pair() {
            pending.list_path = Some(path);
            pending.list_body = Some(body);
        }
        if self.defer_disk {
            if pending.created_file
                && let DiskBody::Create { path, .. } = &pending.body
            {
                self.file = Some(path.clone());
            }
            self.pending_disk = Some(pending);
            return Ok(());
        }
        let created = pending.created_file;
        let path = pending.body.path().to_path_buf();
        apply_pending_disk(pending)?;
        if created {
            self.file = Some(path);
        }
        Ok(())
    }

    fn attach_list(&mut self) {
        let Some((path, body)) = self.list_pair() else {
            return;
        };
        if let Some(pending) = &mut self.pending_disk {
            pending.list_path = Some(path);
            pending.list_body = Some(body);
        }
    }

    fn session_path(&self) -> Result<PathBuf, SessionError> {
        if let Some(path) = &self.file {
            return Ok(path.clone());
        }
        let Persist::Disk { root } = &self.persist else {
            return Err(SessionError::Store);
        };
        let dir = root.join(encode_cwd(&self.header.cwd));
        ensure_dir(root)?;
        ensure_dir(&dir)?;
        let name = format!(
            "{}_{}.jsonl",
            file_stamp(&self.header.timestamp),
            self.header.id
        );
        Ok(dir.join(name))
    }

    fn snapshot_body(&self) -> Result<String, SessionError> {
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
        Ok(body)
    }

    fn list_pair(&self) -> Option<(PathBuf, String)> {
        let Persist::Disk { root } = &self.persist else {
            return None;
        };
        let path = root
            .join(encode_cwd(&self.header.cwd))
            .join(format!("{}.list", self.header.id));
        let record = ListRecord {
            id: self.header.id.clone(),
            timestamp: self.header.timestamp.clone(),
            updated_at: self.updated_at().to_string(),
            preview: self.preview(),
            cwd: self.header.cwd.clone(),
            leaf_id: self.leaf_id.clone(),
            entry_count: self.entry_count(),
            visibility: self.visibility().as_str().to_string(),
            origin: self.origin().as_str().to_string(),
        };
        let body = serde_json::to_string(&record).ok()?;
        Some((path, body))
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

fn list_record(session: &Session) -> ListRecord {
    ListRecord {
        id: session.id().to_string(),
        timestamp: session.created_at().to_string(),
        updated_at: session.updated_at().to_string(),
        preview: session.preview(),
        cwd: session.cwd().to_string(),
        leaf_id: session.leaf_id().map(str::to_string),
        entry_count: session.entry_count(),
        visibility: session.visibility().as_str().to_string(),
        origin: session.origin().as_str().to_string(),
    }
}

fn summary_of(session: &Session) -> ConversationSummary {
    ConversationSummary {
        id: session.id().to_string(),
        timestamp: session.created_at().to_string(),
        updated_at: session.updated_at().to_string(),
        preview: session.preview(),
        cwd: session.cwd().to_string(),
        leaf_id: session.leaf_id().map(str::to_string),
        entry_count: session.entry_count(),
        visibility: session.visibility(),
        origin: session.origin(),
        active_sub_agent_count: 0,
    }
}

fn read_summary(path: &Path) -> Option<ConversationSummary> {
    let text = read_capped(path, MAX_LIST_BYTES).ok()?;
    let record: ListRecord = serde_json::from_str(&text).ok()?;
    Some(ConversationSummary {
        id: record.id,
        timestamp: record.timestamp,
        updated_at: record.updated_at,
        preview: record.preview,
        cwd: record.cwd,
        leaf_id: record.leaf_id,
        entry_count: record.entry_count,
        visibility: ConversationVisibility::parse(&record.visibility),
        origin: ConversationOrigin::parse(&record.origin),
        active_sub_agent_count: 0,
    })
}

enum LoadError {
    Header,
    Io(std::io::Error),
}

fn load_file(path: &Path) -> Result<Session, LoadError> {
    let text = match read_capped(path, MAX_SESSION_BYTES) {
        Ok(text) => text,
        Err(ReadCapError::TooLarge) => return Err(LoadError::Header),
        Err(ReadCapError::Io(error)) => return Err(LoadError::Io(error)),
    };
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
        defer_disk: false,
        disk_busy: false,
        pending_disk: None,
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
