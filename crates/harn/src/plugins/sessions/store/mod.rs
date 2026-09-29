//! Append-only jsonl sessions.
//!
//! One file is one conversation tree. The leaf path is the model context.
//! The file is created on the first user message.

mod format;
mod tree;
mod wire;

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

pub(crate) use format::{Body, Entry, MAX_SESSION_BYTES, encode_cwd};
pub(crate) use tree::{ProjectedMessage, ProjectedRole, Projection};

use format::{Header, JsonLine, SESSION_VERSION, entry_from_line, header_from_line, non_empty};

/// Failure while reading or writing a session. Client text stays static.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SessionError {
    /// The entry id is not in this session.
    #[error("entry not found")]
    NotFound,
    /// The file is at [`MAX_SESSION_BYTES`].
    #[error("session file is full")]
    TooLarge,
    /// A line could not be parsed. Further appends are refused.
    #[error("session file is corrupt")]
    Corrupt,
    /// Compaction has no older messages to replace.
    #[error("nothing to compact")]
    NothingToCompact,
    /// The file could not be written.
    #[error("failed to store the session")]
    Store,
}

impl SessionError {
    /// Short reason safe to store on the event bus.
    pub(crate) fn client_reason(&self) -> &'static str {
        match self {
            Self::NotFound => "entry not found",
            Self::TooLarge => "session file is full",
            Self::Corrupt => "session file is corrupt",
            Self::NothingToCompact => "nothing to compact",
            Self::Store => "failed to store the session",
        }
    }
}

#[derive(Clone)]
enum Persist {
    Memory,
    Disk { root: PathBuf },
}

/// One conversation tree.
pub(crate) struct Session {
    header: Header,
    pub(super) entries: Vec<Entry>,
    pub(super) index: HashMap<String, usize>,
    pub(super) leaf_id: Option<String>,
    file: Option<PathBuf>,
    bytes: u64,
    sealed: bool,
    persist: Persist,
}

/// Assistant fields stored on one reply entry.
pub(crate) struct AssistantDraft {
    pub(crate) text: String,
    pub(crate) model: String,
    pub(crate) thinking: String,
    pub(crate) reasoning: String,
    pub(crate) prompt_tokens: Option<u32>,
    pub(crate) cached_tokens: Option<u32>,
}

/// Tool fields stored on one tool entry.
pub(crate) struct ToolDraft {
    pub(crate) name: String,
    pub(crate) phase: String,
    pub(crate) ok: bool,
    pub(crate) error: String,
    pub(crate) arguments: String,
}

impl Session {
    /// An in-memory session. Tests use this so they do not write `~/.harn`.
    #[cfg(test)]
    pub(crate) fn memory(cwd: &str) -> Self {
        Self::fresh(cwd, Persist::Memory)
    }

    /// A disk session that stays in memory until the first user message.
    #[cfg(test)]
    pub(crate) fn disk(root: &Path, cwd: &str) -> Self {
        Self::fresh(
            cwd,
            Persist::Disk {
                root: root.to_path_buf(),
            },
        )
    }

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

    pub(crate) fn id(&self) -> &str {
        &self.header.id
    }

    pub(crate) fn leaf_id(&self) -> Option<&str> {
        self.leaf_id.as_deref()
    }

    pub(crate) fn cwd(&self) -> &str {
        &self.header.cwd
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn parent_session(&self) -> Option<&str> {
        self.header.parent_session.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub(crate) fn append_user(&mut self, text: &str) -> Result<String, SessionError> {
        self.push(Body::User {
            text: text.to_string(),
        })
    }

    pub(crate) fn append_assistant(
        &mut self,
        draft: AssistantDraft,
    ) -> Result<String, SessionError> {
        self.push(Body::Assistant {
            text: draft.text,
            model: non_empty(&draft.model),
            thinking: non_empty(&draft.thinking),
            reasoning: non_empty(&draft.reasoning),
            prompt_tokens: draft.prompt_tokens,
            cached_tokens: draft.cached_tokens,
        })
    }

    pub(crate) fn append_tool(&mut self, draft: ToolDraft) -> Result<String, SessionError> {
        self.push(Body::Tool {
            name: draft.name,
            phase: draft.phase,
            ok: draft.ok,
            error: draft.error,
            arguments: draft.arguments,
        })
    }

    pub(crate) fn append_model(&mut self, model: &str) -> Result<String, SessionError> {
        self.push(Body::Model {
            model: model.to_string(),
        })
    }

    pub(crate) fn append_thinking(&mut self, level: &str) -> Result<String, SessionError> {
        self.push(Body::Thinking {
            level: level.to_string(),
        })
    }

    /// Append a compaction entry.
    ///
    /// `first_kept` `None` stores this entry's own id, so no older entry is kept.
    pub(crate) fn append_compaction(
        &mut self,
        summary: &str,
        first_kept: Option<&str>,
        tokens_before: u32,
    ) -> Result<String, SessionError> {
        let id = fresh_id(&self.index);
        let kept = first_kept.unwrap_or(&id).to_string();
        self.push_with_id(
            id,
            Body::Compaction {
                summary: summary.to_string(),
                first_kept_id: kept,
                tokens_before,
            },
        )
    }

    /// Move to a session entry and persist the navigation.
    ///
    /// A user entry selects its parent so the user can edit it before resubmitting.
    pub(crate) fn branch_to(
        &mut self,
        entry_id: &str,
        summary: Option<&str>,
    ) -> Result<(), SessionError> {
        let target = self
            .index
            .get(entry_id)
            .and_then(|index| self.entries.get(*index))
            .ok_or(SessionError::NotFound)?
            .clone();
        let target_id = match &target.body {
            Body::User { .. } => target.parent_id.clone(),
            _ => Some(target.id.clone()),
        };
        let from_id = self.leaf_id.clone().unwrap_or_else(|| "root".to_string());
        let old = self.leaf_id.clone();
        self.leaf_id = target_id;
        if let Err(err) = self.push(Body::Branch {
            from_id,
            summary: summary.unwrap_or_default().to_string(),
        }) {
            self.leaf_id = old;
            return Err(err);
        }
        Ok(())
    }

    /// Write the path to `entry_id` into a new file and make it active.
    ///
    /// An empty id uses the current leaf. The header records the source path.
    pub(crate) fn fork(&mut self, entry_id: Option<&str>) -> Result<(), SessionError> {
        let leaf = match entry_id {
            Some(id) if !id.is_empty() => {
                if !self.index.contains_key(id) {
                    return Err(SessionError::NotFound);
                }
                id.to_string()
            }
            _ => self.leaf_id.clone().ok_or(SessionError::NotFound)?,
        };
        let path = self.walk(Some(leaf.as_str()));
        if path.is_empty() {
            return Err(SessionError::NotFound);
        }
        let parent_session = self
            .file
            .as_ref()
            .map(|path| path.display().to_string())
            .or_else(|| Some(self.header.id.clone()));
        let mut relinked = Vec::with_capacity(path.len());
        let mut parent = None;
        for entry in path {
            let mut copy = entry.clone();
            copy.parent_id = parent.clone();
            parent = Some(copy.id.clone());
            relinked.push(copy);
        }
        let header = Header {
            version: SESSION_VERSION,
            id: fresh_id(&HashMap::new()),
            timestamp: timestamp_now(),
            cwd: self.header.cwd.clone(),
            parent_session,
        };
        let bytes = line_len(&header.to_line())?.saturating_add(entries_len(&relinked)?);
        if bytes > MAX_SESSION_BYTES {
            return Err(SessionError::TooLarge);
        }
        let mut next = Self {
            header,
            entries: relinked,
            index: HashMap::new(),
            leaf_id: None,
            file: None,
            bytes,
            sealed: false,
            persist: self.persist.clone(),
        };
        next.reindex();
        if matches!(next.persist, Persist::Disk { .. }) {
            next.write_all()?;
        }
        *self = next;
        Ok(())
    }

    /// Close this file and start an empty in-memory session in the same place.
    pub(crate) fn start_new(&mut self) {
        let cwd = self.header.cwd.clone();
        let persist = self.persist.clone();
        *self = Self::fresh(&cwd, persist);
    }

    #[cfg(test)]
    pub(crate) fn testing_set_bytes(&mut self, bytes: u64) {
        self.bytes = bytes;
    }

    fn fresh(cwd: &str, persist: Persist) -> Self {
        let header = Header {
            version: SESSION_VERSION,
            id: fresh_id(&HashMap::new()),
            timestamp: timestamp_now(),
            cwd: cwd.to_string(),
            parent_session: None,
        };
        let bytes = line_len(&header.to_line()).unwrap_or(0);
        Self {
            header,
            entries: Vec::new(),
            index: HashMap::new(),
            leaf_id: None,
            file: None,
            bytes,
            sealed: false,
            persist,
        }
    }

    fn push(&mut self, body: Body) -> Result<String, SessionError> {
        let id = fresh_id(&self.index);
        self.push_with_id(id, body)
    }

    fn push_with_id(&mut self, id: String, body: Body) -> Result<String, SessionError> {
        if self.sealed {
            return Err(SessionError::Corrupt);
        }
        let parent = self.leaf_id.clone();
        let entry = Entry {
            id,
            parent_id: parent.clone(),
            timestamp: timestamp_now(),
            body,
        };
        let line = json_line(&entry.to_line())?;
        let extra = (line.len() as u64).saturating_add(1);
        if self.bytes.saturating_add(extra) > MAX_SESSION_BYTES {
            return Err(SessionError::TooLarge);
        }
        let flush = self.file.is_none() && flushes(&entry.body);
        let id = entry.id.clone();
        self.index.insert(id.clone(), self.entries.len());
        self.entries.push(entry);
        self.leaf_id = Some(id.clone());
        self.bytes = self.bytes.saturating_add(extra);
        if let Err(err) = self.sync(flush, &line) {
            self.entries.pop();
            self.index.remove(&id);
            self.leaf_id = parent;
            self.bytes = self.bytes.saturating_sub(extra);
            return Err(err);
        }
        Ok(id)
    }

    fn sync(&mut self, flush_all: bool, line: &str) -> Result<(), SessionError> {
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

    fn write_all(&mut self) -> Result<(), SessionError> {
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
        file.write_all(body.as_bytes()).map_err(store_io)?;
        file.flush().map_err(store_io)?;
        self.file = Some(path);
        Ok(())
    }

    fn reindex(&mut self) {
        self.index.clear();
        self.leaf_id = None;
        for (index, entry) in self.entries.iter().enumerate() {
            self.index.insert(entry.id.clone(), index);
            self.leaf_id = Some(entry.id.clone());
        }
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

fn flushes(body: &Body) -> bool {
    matches!(
        body,
        Body::User { .. }
            | Body::Assistant { .. }
            | Body::Tool { .. }
            | Body::Compaction { .. }
            | Body::Branch { .. }
    )
}

fn fresh_id(used: &HashMap<String, usize>) -> String {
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

fn timestamp_now() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_utc(duration.as_secs(), duration.subsec_millis())
}

fn format_utc(secs: u64, millis: u32) -> String {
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

fn json_line(line: &JsonLine) -> Result<String, SessionError> {
    serde_json::to_string(line).map_err(|err| {
        tracing::warn!(error = %err, "session encode failed");
        SessionError::Store
    })
}

fn line_len(line: &JsonLine) -> Result<u64, SessionError> {
    let text = json_line(line)?;
    Ok((text.len() as u64).saturating_add(1))
}

fn entries_len(entries: &[Entry]) -> Result<u64, SessionError> {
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
    };
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<JsonLine>(line) else {
            session.sealed = true;
            break;
        };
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

#[cfg(test)]
mod tests;
