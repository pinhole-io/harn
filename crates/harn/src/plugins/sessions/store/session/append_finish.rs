use super::*;

impl Session {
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

    pub(super) fn append_user_entry(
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
        let line =
            super::super::persistence::json_line(&pending_line(&id, &pending, &timestamp_now()))?;
        let extra = (line.len() as u64).saturating_add(1);
        if self.bytes.saturating_add(extra) > super::super::format::MAX_SESSION_BYTES {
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
            encoded.push(super::super::persistence::json_line(&line)?);
        }
        let extra = encoded.iter().fold(0u64, |total, line| {
            total.saturating_add((line.len() as u64).saturating_add(1))
        });
        if self.bytes.saturating_add(extra) > super::super::format::MAX_SESSION_BYTES {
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

    pub(super) fn rollback_finish(
        &mut self,
        pending: Vec<(String, StoredPending)>,
        bytes: u64,
        previous_file: Option<PathBuf>,
        created_file: bool,
        staged_before: Option<super::super::persistence::PendingDisk>,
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
        if let (Some(path), Some(len)) = (&self.file, prior_len)
            && let Ok(file) = std::fs::OpenOptions::new().write(true).open(path)
        {
            let _ = file.set_len(len);
            let _ = file.sync_all();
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
        if bytes > super::super::format::MAX_SESSION_BYTES {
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

    pub(in super::super) fn fresh(cwd: &str, persist: Persist) -> Self {
        Self::fresh_with_visibility(cwd, persist, ConversationVisibility::User)
    }

    pub(in super::super) fn fresh_with_visibility(
        cwd: &str,
        persist: Persist,
        visibility: ConversationVisibility,
    ) -> Self {
        Self::fresh_with_origin(cwd, persist, visibility, ConversationOrigin::User)
    }
}
