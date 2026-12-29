use super::*;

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

    pub(super) fn load_in_dir(dir: &Path, root: &Path, id: &str) -> Option<Self> {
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

    pub(super) fn delete_in_dir(dir: &Path, id: &str) -> Result<bool, SessionError> {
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
}

pub(super) enum LoadError {
    Header,
    Io(std::io::Error),
}

pub(super) fn load_file(path: &Path) -> Result<Session, LoadError> {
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

pub(super) fn newest_jsonl(dir: &Path) -> Option<PathBuf> {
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
