use super::*;

impl Control {
    pub(crate) fn create(
        path: &Path,
        body: Option<&str>,
        depth: Option<usize>,
    ) -> Result<Self, SandboxError> {
        let target = normalize_path(path)?;
        Self::create_for_target(target, body, depth, None)
    }

    pub(crate) fn create_existing(path: &Path, depth: Option<usize>) -> Result<Self, SandboxError> {
        let target = path.canonicalize().map_err(|_| SandboxError::NotFound)?;
        Self::create_for_target(target, None, depth, None)
    }

    pub(crate) fn create_read(path: &Path, start: u64, count: u64) -> Result<Self, SandboxError> {
        let target = path.canonicalize().map_err(|_| SandboxError::NotFound)?;
        Self::create_for_target(target, None, None, Some((start, count)))
    }

    pub(crate) fn create_for_target(
        target: PathBuf,
        body: Option<&str>,
        depth: Option<usize>,
        read_window: Option<(u64, u64)>,
    ) -> Result<Self, SandboxError> {
        let bytes = path_bytes(&target)?;
        let dir = fresh_dir()?;
        let mut path_line = bytes;
        path_line.push(b'\n');
        write_bytes(&dir.join("harn-path"), &path_line)?;
        if let Some(body) = body {
            write_bytes(&dir.join("harn-body"), body.as_bytes())?;
        }
        if let Some(depth) = depth {
            write_bytes(&dir.join("harn-depth"), format!("{depth}\n").as_bytes())?;
        }
        if let Some((start, count)) = read_window {
            write_bytes(&dir.join("harn-start"), format!("{start}\n").as_bytes())?;
            write_bytes(&dir.join("harn-count"), format!("{count}\n").as_bytes())?;
        }
        Ok(Self { dir, target })
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub(crate) fn normalize_path(path: &Path) -> Result<PathBuf, SandboxError> {
    let mut lexical = PathBuf::new();
    if !path.is_absolute() {
        return Err(SandboxError::InvalidPath);
    }
    for component in path.components() {
        match component {
            Component::Prefix(_) => return Err(SandboxError::InvalidPath),
            Component::RootDir => lexical.push(component),
            Component::CurDir => {}
            Component::ParentDir => {
                if !lexical.pop() || lexical.as_os_str().is_empty() {
                    return Err(SandboxError::InvalidPath);
                }
            }
            Component::Normal(part) => lexical.push(part),
        }
    }
    let mut missing = Vec::new();
    let mut prefix = lexical;
    loop {
        if prefix == Path::new("/") {
            return Err(SandboxError::InvalidPath);
        }
        match std::fs::symlink_metadata(&prefix) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(SandboxError::InvalidPath),
            Ok(_) => break,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(SandboxError::Failed),
        }
        let name = prefix
            .file_name()
            .ok_or(SandboxError::InvalidPath)?
            .to_os_string();
        if !prefix.pop() {
            return Err(SandboxError::InvalidPath);
        }
        missing.push(name);
    }
    let mut resolved = prefix.canonicalize().map_err(|_| SandboxError::NotFound)?;
    for name in missing.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

pub(crate) fn path_bytes(path: &Path) -> Result<Vec<u8>, SandboxError> {
    if !path.is_absolute() {
        return Err(SandboxError::InvalidPath);
    }
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    if bytes.is_empty() || bytes.contains(&0) || bytes.contains(&b'\n') {
        return Err(SandboxError::InvalidPath);
    }
    Ok(bytes.to_vec())
}

pub(crate) fn fresh_dir() -> Result<PathBuf, SandboxError> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let path = control_root().join(format!("harn-sandbox-{}-{nanos}-{n}", std::process::id()));
    let mut builder = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&path).map_err(|_| SandboxError::Failed)?;
    Ok(path)
}

pub(crate) fn control_root() -> PathBuf {
    let mut candidates = Vec::new();
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        candidates.push(PathBuf::from(runtime).join("harn-sandbox"));
    }
    candidates.push(std::env::temp_dir().join("harn-sandbox"));
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/harn-sandbox"));
    for root in candidates {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        if builder.create(&root).is_err() && !root.is_dir() {
            continue;
        }
        let probe = root.join(format!(".probe-{}", std::process::id()));
        if std::fs::write(&probe, b"ok").is_ok() {
            let _ = std::fs::remove_file(&probe);
            return root;
        }
    }
    std::env::temp_dir().join("harn-sandbox")
}

pub(crate) fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), SandboxError> {
    std::fs::write(path, bytes).map_err(|_| SandboxError::Failed)
}

pub(crate) fn validate_grep_inputs(pattern: &str, glob: Option<&str>) -> Result<(), SandboxError> {
    if pattern.is_empty() || pattern.contains('\0') || pattern.contains('\n') {
        return Err(SandboxError::InvalidPattern);
    }
    if let Some(glob) = glob
        && (glob.is_empty() || glob.contains('\0') || glob.contains('\n'))
    {
        return Err(SandboxError::InvalidGlob);
    }
    Ok(())
}

pub(crate) fn parse_read_window(stdout: &str, stderr: &str, start: u64) -> ReadWindow {
    let next = stderr.lines().rev().find_map(|line| {
        line.strip_prefix(NEXT_MARKER)
            .and_then(|value| value.parse::<u64>().ok())
    });
    let lines = if stdout.is_empty() {
        0
    } else {
        u64::try_from(stdout.lines().count()).unwrap_or(u64::MAX)
    };
    ReadWindow {
        text: stdout.to_string(),
        start,
        lines,
        next,
    }
}

pub(crate) fn select_line_window<R: std::io::BufRead>(
    reader: R,
    start: u64,
    count: u64,
) -> Result<ReadWindow, SandboxError> {
    let mut text = String::new();
    let mut lines = 0_u64;
    let mut next = None;
    let mut bytes = 0_usize;
    for (index, line) in reader.lines().enumerate() {
        let line_number = u64::try_from(index)
            .map_err(|_| SandboxError::InvalidStart)?
            .saturating_add(1);
        if line_number < start {
            continue;
        }
        if count > 0 && lines >= count {
            next = Some(line_number);
            break;
        }
        let line = line.map_err(|_| SandboxError::NotUtf8)?;
        let mut chunk = line;
        chunk.push('\n');
        if bytes.saturating_add(chunk.len()) > MAX_FILE_BYTES {
            if lines == 0 {
                return Err(SandboxError::FileTooLarge);
            }
            next = Some(line_number);
            break;
        }
        bytes = bytes.saturating_add(chunk.len());
        text.push_str(&chunk);
        lines = lines.saturating_add(1);
    }
    Ok(ReadWindow {
        text,
        start,
        lines,
        next,
    })
}

pub(crate) fn io_message(err: &std::io::Error) -> SandboxError {
    match err.kind() {
        std::io::ErrorKind::NotFound => SandboxError::NotFound,
        _ => SandboxError::Failed,
    }
}
