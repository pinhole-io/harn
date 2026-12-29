use super::*;

/// Start one long-running shell command inside a fail-closed Bubblewrap sandbox.
///
/// The process has no network, only `cwd` is writable, and the process
/// namespace is required so stopping the handle also stops its descendants.
/// A `docker` command that `bins` would run on the host returns an error.
pub async fn start_background(
    cwd: &Path,
    command: &str,
    bins: &HostBins,
) -> Result<BackgroundProcess, SandboxError> {
    if command.is_empty() || command.contains('\0') {
        return Err(SandboxError::InvalidCommand);
    }
    let cwd = cwd.canonicalize().map_err(|_| SandboxError::InvalidPath)?;
    if !cwd.is_dir() {
        return Err(SandboxError::InvalidPath);
    }
    check_command(&cwd, command)?;
    match docker::prepare(&cwd, command, bins) {
        Ok(Some(_)) => return Err(SandboxError::DockerBackgroundRefused),
        Ok(None) => {}
        Err(error) => return Err(error),
    }
    let policy = ExecPolicy {
        cwd: cwd.clone(),
        writable_roots: vec![cwd],
        allow_network: false,
        env: EnvPolicy::Clean {
            allowlist: Vec::new(),
        },
        max_output_bytes: MAX_BACKGROUND_OUTPUT,

        env_overrides: Vec::new(),
    };
    WorkspaceBubblewrapSandbox
        .start_shell_process(&policy, command)
        .await
        .map_err(background_error)
}

/// Host toolchain directory. It is mounted read-only so `cargo` can run.
/// `~/.cargo` stays outside the sandbox, so credential files stay unmounted.
pub(crate) fn rustc_sysroot() -> Option<PathBuf> {
    static CACHE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if let Some(path) = CACHE.get() {
        return Some(path.clone());
    }
    let output = std::process::Command::new("rustc")
        .arg("--print")
        .arg("sysroot")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let path = PathBuf::from(text.trim());
    if path.is_dir() && path != Path::new("/") {
        let _ = CACHE.set(path.clone());
        Some(path)
    } else {
        None
    }
}

pub(crate) fn toolchain_mount(sysroot: Option<&Path>, cwd: &Path) -> Vec<PathBuf> {
    let Some(sysroot) = sysroot else {
        return Vec::new();
    };
    let covered = ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc"]
        .iter()
        .any(|root| sysroot.starts_with(root));
    if covered || sysroot.starts_with(cwd) || cwd.starts_with(sysroot) {
        return Vec::new();
    }
    vec![sysroot.to_path_buf()]
}

pub(crate) async fn shell_when(
    available: bool,
    cwd: &Path,
    command: &str,
    bins: &HostBins,
) -> Result<ShellOutput, SandboxError> {
    if command.is_empty() || command.contains('\0') {
        return Err(SandboxError::InvalidCommand);
    }
    let cwd = cwd.canonicalize().map_err(|_| SandboxError::InvalidPath)?;
    if !cwd.is_dir() {
        return Err(SandboxError::InvalidPath);
    }
    check_command(&cwd, command)?;
    if let Some(plan) = docker::prepare(&cwd, command, bins)? {
        return docker::execute(
            &cwd,
            &plan,
            Path::new("docker"),
            docker::Limits {
                timeout: TIMEOUT,
                max_output: MAX_SHELL_OUTPUT,
            },
        )
        .await;
    }
    gate(available)?;
    let mut policy = ExecPolicy {
        cwd: cwd.clone(),
        writable_roots: vec![cwd.clone()],
        allow_network: false,
        env: EnvPolicy::Clean {
            allowlist: Vec::new(),
        },
        max_output_bytes: MAX_SHELL_OUTPUT,

        env_overrides: Vec::new(),
    };
    let sysroot = tokio::task::spawn_blocking(rustc_sysroot)
        .await
        .unwrap_or(None);
    if let Some(root) = sysroot.as_deref() {
        let bin = root.join("bin");
        let path = std::env::var("PATH").unwrap_or_default();
        policy
            .env_overrides
            .push(("PATH".to_string(), format!("{}:{path}", bin.display())));
        policy
            .env_overrides
            .push(("CARGO_HOME".to_string(), "/tmp/harn-cargo".to_string()));
    }
    let mut mounted = toolchain_mount(sysroot.as_deref(), &cwd);
    mounted.extend(worktree::git_mounts(&cwd));
    let run = if mounted.is_empty() {
        WorkspaceBubblewrapSandbox
            .run_shell(&policy, command, TIMEOUT)
            .await
    } else {
        BubblewrapSandbox
            .run_shell_with_read_only_roots(&policy, &mounted, command, TIMEOUT)
            .await
    };
    match run {
        Ok(result) => {
            let exit_code = result.exit_code.ok_or(SandboxError::Failed)?;
            Ok(ShellOutput {
                exit_code,
                stdout: result.stdout,
                stderr: result.stderr,
                truncated: false,
            })
        }
        Err(SandyError::OutputLimitExceeded(_)) => Err(SandboxError::OutputTooLarge),
        Err(SandyError::TimedOut(_)) => Err(SandboxError::TimedOut),
        Err(_) => Err(SandboxError::Failed),
    }
}

/// List a directory inside bubblewrap.
///
/// `max_depth` uses the same meaning as the host walk: `0` lists only the
/// directory's children. The result skips junk directories and stops at 500
/// entries.
pub async fn list(dir: &Path, max_depth: usize) -> Result<Listing, SandboxError> {
    list_capped(dir, max_depth, MAX_LIST_ENTRIES).await
}

/// List a directory inside bubblewrap with a caller-chosen entry cap.
pub async fn list_capped(
    dir: &Path,
    max_depth: usize,
    max_entries: usize,
) -> Result<Listing, SandboxError> {
    ensure_available()?;
    let depth = max_depth.min(MAX_DEPTH).saturating_add(1);
    let control = Control::create_existing(dir, Some(depth))?;
    let policy = read_only_policy(&control.dir, 1024 * 1024)?;
    let result = run_read_only(&policy, &control.target, LIST_CMD).await?;
    match result.exit_code {
        // `find` returns 1 when it cannot read one entry. The listing is still
        // usable, so accept 1 and parse what the walk produced.
        Some(0 | 1) => Ok(parse_listing(&result.stdout, max_entries.max(1))),
        Some(2) => Err(SandboxError::NotFound),
        Some(3) => Err(SandboxError::NotADirectory),
        _ => Err(SandboxError::Failed),
    }
}

pub(crate) async fn store(
    path: &Path,
    content: &str,
    create_only: bool,
) -> Result<(), SandboxError> {
    write_when(BubblewrapSandbox.is_available(), path, content, create_only).await
}

pub(crate) async fn write_when(
    available: bool,
    path: &Path,
    content: &str,
    create_only: bool,
) -> Result<(), SandboxError> {
    gate(available)?;
    if content.len() > MAX_FILE_BYTES {
        return Err(SandboxError::FileTooLarge);
    }
    let parent = writable_ancestor(path)?;
    let control = Control::create(path, Some(content), None)?;
    let policy = policy(&control.dir, Some(&parent), 4096)?;
    let command = if create_only { CREATE_CMD } else { WRITE_CMD };
    let result = run(&policy, command).await?;
    match result.exit_code {
        Some(0) => Ok(()),
        Some(17) => Err(SandboxError::AlreadyExists),
        _ => Err(SandboxError::Failed),
    }
}

pub(crate) fn ensure_available() -> Result<(), SandboxError> {
    gate(WorkspaceBubblewrapSandbox.is_available())
}

pub(crate) fn gate(available: bool) -> Result<(), SandboxError> {
    if available {
        Ok(())
    } else {
        Err(SandboxError::Unavailable)
    }
}

pub(crate) fn background_error(error: SandyError) -> SandboxError {
    match error {
        SandyError::InvalidPolicy(_) => SandboxError::InvalidProcess,
        SandyError::Unavailable(_) => SandboxError::Unavailable,
        SandyError::SpawnFailed(_) | SandyError::Io(_) => SandboxError::ProcessFailed,
        SandyError::TimedOut(_) => SandboxError::ProcessTimedOut,
        SandyError::OutputLimitExceeded(_) => SandboxError::ProcessOutputTooLarge,
    }
}

pub(crate) fn writable_ancestor(path: &Path) -> Result<PathBuf, SandboxError> {
    let mut current = parent_dir(path)?.to_path_buf();
    loop {
        if current == Path::new("/") {
            return Err(SandboxError::InvalidPath);
        }
        if current.exists() {
            return current.canonicalize().map_err(|_| SandboxError::NotFound);
        }
        if !current.pop() {
            return Err(SandboxError::InvalidPath);
        }
    }
}

pub(crate) fn parent_dir(path: &Path) -> Result<&Path, SandboxError> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or(SandboxError::InvalidPath)
}

pub(crate) fn policy(
    cwd: &Path,
    writable: Option<&Path>,
    max_output_bytes: usize,
) -> Result<ExecPolicy, SandboxError> {
    let cwd = cwd.canonicalize().map_err(|_| SandboxError::Failed)?;
    let mut writable_roots = vec![cwd.clone()];
    if let Some(root) = writable {
        let root = root.canonicalize().map_err(|_| SandboxError::NotFound)?;
        writable_roots.push(root);
    }
    Ok(ExecPolicy {
        cwd,
        writable_roots,
        allow_network: false,
        env: EnvPolicy::Clean {
            allowlist: Vec::new(),
        },
        max_output_bytes,

        env_overrides: Vec::new(),
    })
}

pub(crate) fn read_only_policy(
    cwd: &Path,
    max_output_bytes: usize,
) -> Result<ExecPolicy, SandboxError> {
    let cwd = cwd.canonicalize().map_err(|_| SandboxError::Failed)?;
    Ok(ExecPolicy {
        cwd,
        writable_roots: Vec::new(),
        allow_network: false,
        env: EnvPolicy::Clean {
            allowlist: Vec::new(),
        },
        max_output_bytes,

        env_overrides: Vec::new(),
    })
}

pub(crate) async fn run(policy: &ExecPolicy, command: &str) -> Result<ExecResult, SandboxError> {
    match BubblewrapSandbox.run_shell(policy, command, TIMEOUT).await {
        Ok(result) => Ok(result),
        Err(SandyError::OutputLimitExceeded(_)) => Err(SandboxError::FileTooLarge),
        Err(_) => Err(SandboxError::Failed),
    }
}

pub(crate) async fn run_read_only(
    policy: &ExecPolicy,
    root: &Path,
    command: &str,
) -> Result<ExecResult, SandboxError> {
    let mut read_only_roots = vec![root.to_path_buf()];
    if root != policy.cwd {
        read_only_roots.push(policy.cwd.clone());
    }
    match BubblewrapSandbox
        .run_shell_with_read_only_roots(policy, &read_only_roots, command, TIMEOUT)
        .await
    {
        Ok(result) => Ok(result),
        Err(SandyError::OutputLimitExceeded(_)) => Err(SandboxError::FileTooLarge),
        Err(_) => Err(SandboxError::Failed),
    }
}

pub(crate) fn parse_listing(stdout: &str, max_entries: usize) -> Listing {
    let mut entries = Vec::new();
    for record in stdout.split('\0') {
        if record.is_empty() {
            continue;
        }
        let Some((kind, path)) = record.split_once('\t') else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        entries.push(DirEntry {
            path: PathBuf::from(path),
            is_dir: kind == "d",
        });
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let truncated = entries.len() > max_entries;
    entries.truncate(max_entries);
    Listing { entries, truncated }
}
