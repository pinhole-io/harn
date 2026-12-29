use super::*;

impl Session {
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

    pub(in super::super) fn sync(
        &mut self,
        flush_all: bool,
        line: &str,
    ) -> Result<(), SessionError> {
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

    pub(in super::super) fn write_all(&mut self) -> Result<(), SessionError> {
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

    pub(in super::super) fn note_leaf_rollback(&mut self, id: &str, extra: u64) {
        let Some(pending) = &mut self.pending_disk else {
            return;
        };
        pending.rollback_leaf = Some(id.to_string());
        pending.byte_delta = pending.byte_delta.saturating_add(extra);
    }

    pub(in super::super) fn note_pending_rollback(&mut self, id: &str, extra: u64) {
        let Some(pending) = &mut self.pending_disk else {
            return;
        };
        pending.rollback_pending = Some(id.to_string());
        pending.byte_delta = pending.byte_delta.saturating_add(extra);
    }

    pub(in super::super) fn refresh_list(&mut self) -> Result<(), SessionError> {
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

    pub(super) fn stage_append(&mut self, line: &str) -> Result<(), SessionError> {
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

    pub(super) fn dispatch(&mut self, mut pending: PendingDisk) -> Result<(), SessionError> {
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

    pub(super) fn attach_list(&mut self) {
        let Some((path, body)) = self.list_pair() else {
            return;
        };
        if let Some(pending) = &mut self.pending_disk {
            pending.list_path = Some(path);
            pending.list_body = Some(body);
        }
    }

    pub(super) fn session_path(&self) -> Result<PathBuf, SessionError> {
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

    pub(super) fn snapshot_body(&self) -> Result<String, SessionError> {
        let mut body = json_line(&self.header.to_line())?;
        body.push('\n');
        for entry in &self.entries {
            body.push_str(&json_line(&entry.to_line())?);
            body.push('\n');
        }
        for (id, pending) in &self.pending {
            body.push_str(&json_line(&super::super::format::pending_line(
                id,
                pending,
                &timestamp_now(),
            ))?);
            body.push('\n');
        }
        Ok(body)
    }

    pub(super) fn list_pair(&self) -> Option<(PathBuf, String)> {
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

pub(super) fn list_record(session: &Session) -> ListRecord {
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

pub(super) fn summary_of(session: &Session) -> ConversationSummary {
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

pub(super) fn read_summary(path: &Path) -> Option<ConversationSummary> {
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
