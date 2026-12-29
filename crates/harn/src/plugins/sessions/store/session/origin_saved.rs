use super::*;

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

    pub(in super::super) fn entry_count(&self) -> usize {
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

    pub(super) fn leaf_chain(&self) -> Vec<&Entry> {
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

    pub(in super::super) fn fresh_with_origin(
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

    pub(super) fn push(&mut self, body: Body) -> Result<String, SessionError> {
        let id = fresh_id(&self.index);
        self.push_with_id(id, body)
    }

    pub(super) fn push_with_id(&mut self, id: String, body: Body) -> Result<String, SessionError> {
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
        let line = super::super::persistence::json_line(&entry.to_line())?;
        let extra = (line.len() as u64).saturating_add(1);
        if self.bytes.saturating_add(extra) > super::super::format::MAX_SESSION_BYTES {
            return Err(SessionError::TooLarge);
        }
        let flush = self.file.is_none() && super::super::persistence::flushes(&entry.body);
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

    pub(in super::super) fn reindex(&mut self) {
        self.index.clear();
        self.leaf_id = None;
        for (index, entry) in self.entries.iter().enumerate() {
            self.index.insert(entry.id.clone(), index);
            self.leaf_id = Some(entry.id.clone());
        }
    }
}
