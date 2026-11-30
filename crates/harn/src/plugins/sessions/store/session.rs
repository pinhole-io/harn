use std::collections::HashMap;
#[cfg(test)]
use std::path::Path;
#[cfg(not(test))]
use std::path::Path;
use std::path::PathBuf;

use super::error::SessionError;
use super::format::{
    Body, ConversationOrigin, ConversationVisibility, Entry, Header, SESSION_VERSION, StoredImage,
    StoredPending, activated_line, cancelled_line, non_empty, pending_line,
};
use super::persistence::{entries_len, fresh_id, line_len, timestamp_now};

#[derive(Clone)]
pub(super) enum Persist {
    Memory,
    Disk { root: PathBuf },
}

/// One saved transcript line.
pub(crate) struct SavedLine {
    pub role: SavedRole,
    pub text: String,
}

/// Who wrote a [`SavedLine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SavedRole {
    User,
    Assistant,
    Thinking,
    Tool,
}

impl SavedLine {
    fn user(text: String) -> Self {
        Self {
            role: SavedRole::User,
            text,
        }
    }

    fn assistant(text: String) -> Self {
        Self {
            role: SavedRole::Assistant,
            text,
        }
    }

    fn thinking(text: String) -> Self {
        Self {
            role: SavedRole::Thinking,
            text,
        }
    }

    fn tool(text: String) -> Self {
        Self {
            role: SavedRole::Tool,
            text,
        }
    }
}

/// One conversation tree.
pub(crate) struct Session {
    pub(super) header: Header,
    pub(super) entries: Vec<Entry>,
    pub(super) index: HashMap<String, usize>,
    pub(super) leaf_id: Option<String>,
    pub(super) file: Option<PathBuf>,
    pub(super) bytes: u64,
    pub(super) sealed: bool,
    pub(super) persist: Persist,
    pub(super) pending: Vec<(String, StoredPending)>,
    pub(super) defer_disk: bool,
    pub(super) disk_busy: bool,
    pub(super) pending_disk: Option<super::persistence::PendingDisk>,
}

/// Assistant fields stored on one reply entry.
pub(crate) struct AssistantDraft {
    pub(crate) text: String,
    pub(crate) model: String,
    pub(crate) thinking: String,
    pub(crate) reasoning: String,
    pub(crate) prompt_tokens: Option<u32>,
    pub(crate) cached_tokens: Option<u32>,
    pub(crate) command_id: String,
}

/// Tool fields stored on one tool entry.
pub(crate) struct ToolDraft {
    pub(crate) name: String,
    pub(crate) phase: String,
    pub(crate) ok: bool,
    pub(crate) error: String,
    pub(crate) arguments: String,
    pub(crate) command_id: String,
    pub(crate) call_id: String,
    pub(crate) result: String,
}

impl Session {
    /// An in-memory session. Tests use this so they do not write `~/.harn`.
    #[cfg(test)]
    pub(crate) fn memory(cwd: &str) -> Self {
        Self::fresh_with_visibility(cwd, Persist::Memory, ConversationVisibility::User)
    }

    /// Build an in-memory conversation with explicit visibility and origin.
    pub(crate) fn memory_with_origin(
        cwd: &str,
        visibility: ConversationVisibility,
        origin: ConversationOrigin,
    ) -> Self {
        Self::fresh_with_origin(cwd, Persist::Memory, visibility, origin)
    }

    /// A disk session that stays in memory until the first user message.
    #[cfg(test)]
    pub(crate) fn disk(root: &Path, cwd: &str) -> Self {
        Self::disk_with_visibility(root, cwd, ConversationVisibility::User)
    }

    /// Build a durable conversation that creates its file on first content.
    pub(crate) fn disk_with_visibility(
        root: &Path,
        cwd: &str,
        visibility: ConversationVisibility,
    ) -> Self {
        Self::fresh_with_visibility(
            cwd,
            Persist::Disk {
                root: root.to_path_buf(),
            },
            visibility,
        )
    }

    /// Build a durable conversation with explicit visibility and origin.
    pub(crate) fn disk_with_origin(
        root: &Path,
        cwd: &str,
        visibility: ConversationVisibility,
        origin: ConversationOrigin,
    ) -> Self {
        Self::fresh_with_origin(
            cwd,
            Persist::Disk {
                root: root.to_path_buf(),
            },
            visibility,
            origin,
        )
    }

    pub(super) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn id(&self) -> &str {
        &self.header.id
    }

    /// Visibility stored in the conversation header.
    pub(crate) fn visibility(&self) -> ConversationVisibility {
        self.header.visibility
    }

    /// Origin stored in the conversation header.
    pub(crate) fn origin(&self) -> ConversationOrigin {
        self.header.origin
    }

    pub(crate) fn created_at(&self) -> &str {
        &self.header.timestamp
    }

    pub(crate) fn updated_at(&self) -> &str {
        self.entries
            .last()
            .map(|entry| entry.timestamp.as_str())
            .unwrap_or(self.created_at())
    }

    /// Lines along the leaf path. A busy turn can show another thread from this.
    pub(crate) fn saved_lines(&self) -> Vec<SavedLine> {
        let mut lines = Vec::new();
        for entry in self.leaf_chain() {
            match &entry.body {
                Body::User { text, .. } if !text.is_empty() => {
                    lines.push(SavedLine::user(text.clone()));
                }
                Body::Assistant {
                    text, reasoning, ..
                } => {
                    if let Some(reasoning) = reasoning.as_ref().filter(|text| !text.is_empty()) {
                        lines.push(SavedLine::thinking(reasoning.clone()));
                    }
                    if !text.is_empty() {
                        lines.push(SavedLine::assistant(text.clone()));
                    }
                }
                Body::Tool {
                    name, phase, error, ..
                } => {
                    let text = if error.is_empty() {
                        format!("{name} {phase}")
                    } else {
                        format!("{name} {phase} {error}")
                    };
                    let text = text.trim().to_string();
                    if !text.is_empty() {
                        lines.push(SavedLine::tool(text));
                    }
                }
                _ => {}
            }
        }
        lines
    }

    pub(crate) fn saved_model(&self) -> String {
        self.leaf_chain()
            .iter()
            .rev()
            .find_map(|entry| match &entry.body {
                Body::Model { model } => Some(model.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub(crate) fn saved_thinking(&self) -> String {
        self.leaf_chain()
            .iter()
            .rev()
            .find_map(|entry| match &entry.body {
                Body::Thinking { level } => Some(level.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn leaf_chain(&self) -> Vec<&Entry> {
        let mut chain = Vec::new();
        let mut cursor = self.leaf_id.clone();
        let mut guard = 0usize;
        while let Some(id) = cursor {
            if guard == 10_000 {
                break;
            }
            let Some(index) = self.index.get(&id).copied() else {
                break;
            };
            let Some(entry) = self.entries.get(index) else {
                break;
            };
            chain.push(entry);
            cursor = entry.parent_id.clone();
            guard += 1;
        }
        chain.reverse();
        chain
    }

    pub(crate) fn preview(&self) -> String {
        self.entries
            .iter()
            .find_map(|entry| match &entry.body {
                Body::User { text, .. } => Some(preview_text(text)),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub(crate) fn is_durable(&self) -> bool {
        matches!(self.persist, Persist::Disk { .. })
    }

    /// Persist an empty header so a newly created conversation survives restart.
    pub(crate) fn persist_header(&mut self) -> Result<(), SessionError> {
        if self.file.is_none() {
            self.write_all()?;
        }
        Ok(())
    }

    pub(crate) fn leaf_id(&self) -> Option<&str> {
        self.leaf_id.as_deref()
    }

    pub(crate) fn pending_records(&self) -> Vec<StoredPending> {
        self.pending
            .iter()
            .map(|(_, pending)| pending.clone())
            .collect()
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

    #[cfg(test)]
    pub(crate) fn append_user(&mut self, text: &str) -> Result<String, SessionError> {
        self.append_user_with_images(text, Vec::new(), "")
    }

    pub(crate) fn append_user_with_images(
        &mut self,
        text: &str,
        images: Vec<StoredImage>,
        command_id: &str,
    ) -> Result<String, SessionError> {
        self.append_user_entry(text, None, images, command_id)
    }

    /// Store a short transcript line and a longer model prompt (skill invoke).
    pub(crate) fn append_user_with_model_text(
        &mut self,
        text: &str,
        model_text: &str,
        command_id: &str,
    ) -> Result<String, SessionError> {
        let model_text = if model_text == text {
            None
        } else {
            Some(model_text.to_string())
        };
        self.append_user_entry(text, model_text, Vec::new(), command_id)
    }

    fn append_user_entry(
        &mut self,
        text: &str,
        model_text: Option<String>,
        images: Vec<StoredImage>,
        command_id: &str,
    ) -> Result<String, SessionError> {
        self.push(Body::User {
            text: text.to_string(),
            model_text,
            images,
            command_id: command_id.to_string(),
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
            command_id: draft.command_id,
        })
    }

    /// Store a turn that stopped before a reply.
    pub(crate) fn append_failure(
        &mut self,
        text: &str,
        command_id: &str,
    ) -> Result<String, SessionError> {
        self.push(Body::Failure {
            text: text.to_string(),
            command_id: command_id.to_string(),
        })
    }

    pub(crate) fn append_tool(&mut self, draft: ToolDraft) -> Result<String, SessionError> {
        self.push(Body::Tool {
            name: draft.name,
            phase: draft.phase,
            ok: draft.ok,
            error: draft.error,
            arguments: draft.arguments,
            command_id: draft.command_id,
            call_id: draft.call_id,
            result: draft.result,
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

    pub(crate) fn append_pending(&mut self, pending: StoredPending) -> Result<(), SessionError> {
        if self.sealed {
            return Err(SessionError::Corrupt);
        }
        if self.file.is_none() {
            self.write_all()?;
        }
        let id = fresh_id(&self.index);
        let line = super::persistence::json_line(&pending_line(&id, &pending, &timestamp_now()))?;
        let extra = (line.len() as u64).saturating_add(1);
        if self.bytes.saturating_add(extra) > super::format::MAX_SESSION_BYTES {
            return Err(SessionError::TooLarge);
        }
        self.sync(true, &line)?;
        self.bytes = self.bytes.saturating_add(extra);
        self.pending.push((id.clone(), pending));
        self.note_pending_rollback(&id, extra);
        let _ = self.refresh_list();
        Ok(())
    }

    pub(crate) fn finish_pending(
        &mut self,
        command_id: &str,
        cancelled: bool,
    ) -> Result<bool, SessionError> {
        let matched: Vec<(usize, String)> = self
            .pending
            .iter()
            .enumerate()
            .filter(|(_, (_, pending))| pending.command_id == command_id)
            .map(|(index, (id, _))| (index, id.clone()))
            .collect();
        if matched.is_empty() {
            return Ok(false);
        }
        let mut encoded = Vec::with_capacity(matched.len());
        for (_, id) in &matched {
            let line = if cancelled {
                cancelled_line(id, command_id, &timestamp_now())
            } else {
                activated_line(id, command_id, &timestamp_now())
            };
            encoded.push(super::persistence::json_line(&line)?);
        }
        let extra = encoded.iter().fold(0u64, |total, line| {
            total.saturating_add((line.len() as u64).saturating_add(1))
        });
        if self.bytes.saturating_add(extra) > super::format::MAX_SESSION_BYTES {
            return Err(SessionError::TooLarge);
        }

        let snapshot = self.pending.clone();
        let previous_file = self.file.clone();
        let created_file = self.file.is_none();
        let staged_before = self.pending_disk.clone();
        let prior_len = self
            .file
            .as_ref()
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|metadata| metadata.len());
        let prior_bytes = self.bytes;
        for (offset, (index, _)) in matched.iter().enumerate() {
            self.pending.remove(index - offset);
        }
        if created_file && let Err(error) = self.write_all() {
            self.rollback_finish(
                snapshot,
                prior_bytes,
                previous_file,
                created_file,
                staged_before,
                prior_len,
            );
            return Err(error);
        }
        for (index, line) in encoded.iter().enumerate() {
            if let Err(error) = self.sync(true, line) {
                self.rollback_finish(
                    snapshot.clone(),
                    prior_bytes,
                    previous_file.clone(),
                    created_file,
                    staged_before.clone(),
                    prior_len,
                );
                return Err(error);
            }
            let line_bytes = (line.len() as u64).saturating_add(1);
            self.bytes = self.bytes.saturating_add(line_bytes);
            self.note_pending_rollback(&matched[index].1, line_bytes);
        }
        let _ = self.refresh_list();
        Ok(true)
    }

    fn rollback_finish(
        &mut self,
        pending: Vec<(String, StoredPending)>,
        bytes: u64,
        previous_file: Option<PathBuf>,
        created_file: bool,
        staged_before: Option<super::persistence::PendingDisk>,
        prior_len: Option<u64>,
    ) {
        self.pending = pending;
        self.bytes = bytes;
        self.pending_disk = staged_before;
        if self.defer_disk {
            self.file = previous_file;
            return;
        }
        if created_file {
            if let Some(path) = self.file.take() {
                let _ = std::fs::remove_file(path);
            }
            return;
        }
        if let (Some(path), Some(len)) = (&self.file, prior_len) {
            if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
                let _ = file.set_len(len);
                let _ = file.sync_all();
            }
        }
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
        let next = self.fork_copy(entry_id)?;
        *self = next;
        Ok(())
    }

    /// Copy a path into a new independent conversation.
    pub(crate) fn fork_copy(&self, entry_id: Option<&str>) -> Result<Self, SessionError> {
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
            visibility: self.header.visibility,
            origin: ConversationOrigin::User,
        };
        let bytes = line_len(&header.to_line())?.saturating_add(entries_len(&relinked)?);
        if bytes > super::format::MAX_SESSION_BYTES {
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
            pending: self.pending.clone(),
            defer_disk: self.defer_disk,
            disk_busy: false,
            pending_disk: None,
        };
        next.reindex();
        if matches!(next.persist, Persist::Disk { .. }) {
            next.write_all()?;
        }
        Ok(next)
    }

    /// Close this file and start an empty in-memory session in the same place.
    pub(crate) fn start_new(&mut self) {
        let cwd = self.header.cwd.clone();
        let persist = self.persist.clone();
        let defer_disk = self.defer_disk;
        *self = Self::fresh(&cwd, persist);
        self.defer_disk = defer_disk;
    }

    #[cfg(test)]
    pub(crate) fn testing_set_bytes(&mut self, bytes: u64) {
        self.bytes = bytes;
    }

    pub(super) fn fresh(cwd: &str, persist: Persist) -> Self {
        Self::fresh_with_visibility(cwd, persist, ConversationVisibility::User)
    }

    pub(super) fn fresh_with_visibility(
        cwd: &str,
        persist: Persist,
        visibility: ConversationVisibility,
    ) -> Self {
        Self::fresh_with_origin(cwd, persist, visibility, ConversationOrigin::User)
    }

    pub(super) fn fresh_with_origin(
        cwd: &str,
        persist: Persist,
        visibility: ConversationVisibility,
        origin: ConversationOrigin,
    ) -> Self {
        let header = Header {
            version: SESSION_VERSION,
            id: fresh_id(&HashMap::new()),
            timestamp: timestamp_now(),
            cwd: cwd.to_string(),
            parent_session: None,
            visibility,
            origin,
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
            pending: Vec::new(),
            defer_disk: false,
            disk_busy: false,
            pending_disk: None,
        }
    }

    pub(crate) fn defer_disk(&mut self) {
        self.defer_disk = true;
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
        let line = super::persistence::json_line(&entry.to_line())?;
        let extra = (line.len() as u64).saturating_add(1);
        if self.bytes.saturating_add(extra) > super::format::MAX_SESSION_BYTES {
            return Err(SessionError::TooLarge);
        }
        let flush = self.file.is_none() && super::persistence::flushes(&entry.body);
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
        self.note_leaf_rollback(&id, extra);
        let _ = self.refresh_list();
        Ok(id)
    }

    pub(super) fn reindex(&mut self) {
        self.index.clear();
        self.leaf_id = None;
        for (index, entry) in self.entries.iter().enumerate() {
            self.index.insert(entry.id.clone(), index);
            self.leaf_id = Some(entry.id.clone());
        }
    }
}

fn preview_text(text: &str) -> String {
    const MAX_PREVIEW_CHARS: usize = 160;
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= MAX_PREVIEW_CHARS {
        return normalized;
    }
    let mut preview = normalized
        .chars()
        .take(MAX_PREVIEW_CHARS.saturating_sub(1))
        .collect::<String>();
    preview.push('…');
    preview
}
