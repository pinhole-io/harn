//! File operations inside Sandy bubblewrap.
//!
//! File tools use a fixed shell command. The path is loaded into `HARN_PATH`
//! from `./harn-path`. A write reads `./harn-body` and copies those bytes to
//! `HARN_PATH`. Neither value is interpolated into the command.
//!
//! Sandy copies the process environment into the sandbox. This crate does not
//! set `HARN_PATH` there, because that races with other threads.
//!
//! A missing `bwrap` returns an error and does not change the target file.
//! Network stays off. A write binds the nearest existing directory as writable.
//! The command creates missing parents inside that directory. It does not bind `/`.
//! [`shell`] runs the caller command. Its working directory is the only writable root.
//! In a Harn task worktree, the shell also mounts the repo Git data read-only.
//! A command that wipes `/` or the workspace is refused and does not start.
//! One allowlisted `docker` command runs on the host when [`HostBins`] permits it.
//! The Docker socket stays on the host. A refused `docker` command does not start.
//!
//! Grep uses the `grep` crate, which is ripgrep as a library. It does not
//! spawn `rg`. The walk stays under the requested path. A symlink that leaves
//! that path is skipped. `/` is refused.
//!
//! A loopback client can submit a prompt. The model can then call a tool that
//! uses this crate. The worst input is a path, a body, or a shell command.
//! A failure is a short string and does not include file contents.

mod command;
mod docker;
mod error;
mod search;
mod worktree;

pub use docker::HostBins;
pub use error::SandboxError;

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sandy::{
    BubblewrapSandbox, CommandSandbox, EnvPolicy, ExecPolicy, ExecResult,
    SandboxError as SandyError, WorkspaceBubblewrapSandbox,
};

pub use sandy::{ProcessSnapshot, ProcessStatus, SupervisedProcess};

/// A process that remains owned by its caller until it exits or is stopped.
pub type BackgroundProcess = SupervisedProcess;

/// The maximum output retained for each background process stream.
pub const MAX_BACKGROUND_OUTPUT: usize = 256 * 1024;

/// How one tool runs its file operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxType {
    /// Use the host filesystem.
    Off,
    /// Run a shell command as the server user with the inherited environment.
    Host,
    /// Run the operation inside bubblewrap. Fail closed when `bwrap` is missing.
    Bubblewrap,
}

impl SandboxType {
    /// Return whether this sandbox mode can run on the current host.
    pub fn is_available(self) -> bool {
        match self {
            Self::Off | Self::Host => true,
            Self::Bubblewrap => WorkspaceBubblewrapSandbox.is_available(),
        }
    }
}

/// One directory entry from [`list`].
#[derive(Debug, PartialEq, Eq)]
pub struct DirEntry {
    /// Absolute path.
    pub path: PathBuf,
    /// `true` when the entry is a directory. A symlink is a file.
    pub is_dir: bool,
}

/// A capped directory listing.
#[derive(Debug, PartialEq, Eq)]
pub struct Listing {
    /// Entries under the requested directory.
    pub entries: Vec<DirEntry>,
    /// `true` when the walk stopped at the entry cap.
    pub truncated: bool,
}

pub(crate) const MAX_FILE_BYTES: usize = 256 * 1024;
/// Shell and Docker stdout plus stderr stop at this size.
const MAX_SHELL_OUTPUT: usize = 2 * 1024 * 1024;
const MAX_LIST_ENTRIES: usize = 500;
pub(crate) const MAX_GREP_MATCHES: usize = 200;
const MAX_DEPTH: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(30);
const NEXT_MARKER: &str = "__HARN_NEXT__=";

const READ_CMD: &str = r#"IFS= read -r HARN_PATH < ./harn-path || exit 1
IFS= read -r HARN_START < ./harn-start || exit 1
IFS= read -r HARN_COUNT < ./harn-count || exit 1
if [ ! -e "$HARN_PATH" ]; then echo missing >&2; exit 2; fi
if [ ! -f "$HARN_PATH" ]; then echo notfile >&2; exit 3; fi
LC_ALL=C awk -v start="$HARN_START" -v count="$HARN_COUNT" -v max=262144 '
BEGIN { n = 0; bytes = 0; nextline = 0 }
NR < start { next }
{
  if (count > 0 && n >= count) { nextline = NR; exit }
  line = $0 "\n"
  len = length(line)
  if (bytes + len > max) {
    if (n == 0) exit 4
    nextline = NR
    exit
  }
  printf "%s", line
  bytes += len
  n++
}
END {
  if (nextline > 0) printf "__HARN_NEXT__=%d\n", nextline > "/dev/stderr"
}' "$HARN_PATH""#;

const READ_ALL_CMD: &str = r#"IFS= read -r HARN_PATH < ./harn-path || exit 1
if [ ! -e "$HARN_PATH" ]; then echo missing >&2; exit 2; fi
if [ ! -f "$HARN_PATH" ]; then echo notfile >&2; exit 3; fi
cat -- "$HARN_PATH""#;

const WRITE_CMD: &str = r#"IFS= read -r HARN_PATH < ./harn-path || exit 1
parent=${HARN_PATH%/*}
mkdir -p -- "$parent" || exit 1
cat ./harn-body > "$HARN_PATH""#;

const CREATE_CMD: &str = r#"IFS= read -r HARN_PATH < ./harn-path || exit 1
if [ -e "$HARN_PATH" ]; then echo exists >&2; exit 17; fi
parent=${HARN_PATH%/*}
mkdir -p -- "$parent" || exit 1
cat ./harn-body > "$HARN_PATH""#;

const DELETE_CMD: &str = r#"IFS= read -r HARN_PATH < ./harn-path || exit 1
if [ ! -e "$HARN_PATH" ]; then echo missing >&2; exit 2; fi
if [ ! -f "$HARN_PATH" ]; then echo notfile >&2; exit 3; fi
rm -- "$HARN_PATH""#;

const LIST_CMD: &str = r#"IFS= read -r HARN_PATH < ./harn-path || exit 1
IFS= read -r HARN_DEPTH < ./harn-depth || exit 1
if [ ! -e "$HARN_PATH" ]; then echo missing >&2; exit 2; fi
if [ ! -d "$HARN_PATH" ]; then echo notdir >&2; exit 3; fi
find "$HARN_PATH" -mindepth 1 -maxdepth "$HARN_DEPTH" \( -type d \( -name .git -o -name node_modules -o -name target -o -name .venv -o -name venv -o -name __pycache__ -o -name dist -o -name build -o -name .tox -o -name .mypy_cache -o -name .pytest_cache -o -name vendor \) -prune \) -o -printf '%y\t%p\0'"#;

/// One line window from [`read`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadWindow {
    /// Selected text. Ends with a newline when the source line did.
    pub text: String,
    /// First line number in the window. Line 1 is the start of the file.
    pub start: u64,
    /// Number of lines in `text`.
    pub lines: u64,
    /// Next line number when more content remains. `None` at end of file.
    pub next: Option<u64>,
}

/// One match from [`grep`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrepMatch {
    /// Absolute path of the matching file.
    pub path: PathBuf,
    /// 1-based line number.
    pub line: u64,
    /// Matching line text without the trailing newline.
    pub text: String,
}

/// A capped ripgrep result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrepResult {
    /// Matches in ripgrep order.
    pub matches: Vec<GrepMatch>,
    /// `true` when more matches exist beyond the cap.
    pub truncated: bool,
}

/// Read a line window from a text file inside bubblewrap.
///
/// `start` is the first line. Line 1 is the start of the file.
/// `count` is how many lines to return. The returned text stops at 256 KiB.
pub async fn read(path: &Path, start: u64, count: u64) -> Result<ReadWindow, SandboxError> {
    ensure_available()?;
    if start == 0 {
        return Err(SandboxError::InvalidStart);
    }
    if count == 0 {
        return Err(SandboxError::InvalidCount);
    }
    let control = Control::create_read(path, start, count)?;
    let policy = read_only_policy(&control.dir, MAX_FILE_BYTES + 4096)?;
    let result = run_read_only(&policy, &control.target, READ_CMD).await?;
    match result.exit_code {
        Some(0) => Ok(parse_read_window(&result.stdout, &result.stderr, start)),
        Some(2) => Err(SandboxError::NotFound),
        Some(3) => Err(SandboxError::NotAFile),
        Some(4) => Err(SandboxError::FileTooLarge),
        _ => Err(SandboxError::Failed),
    }
}

/// Read a line window from the host filesystem.
pub fn read_host(path: &Path, start: u64, count: u64) -> Result<ReadWindow, SandboxError> {
    if start == 0 {
        return Err(SandboxError::InvalidStart);
    }
    if count == 0 {
        return Err(SandboxError::InvalidCount);
    }
    let meta = std::fs::metadata(path).map_err(|err| io_message(&err))?;
    if !meta.is_file() {
        return Err(SandboxError::NotAFile);
    }
    let file = std::fs::File::open(path).map_err(|err| io_message(&err))?;
    let reader = std::io::BufReader::new(file);
    select_line_window(reader, start, count)
}

/// Read a whole text file inside bubblewrap. Used by apply_patch.
pub async fn read_all(path: &Path) -> Result<String, SandboxError> {
    ensure_available()?;
    let control = Control::create_existing(path, None)?;
    let policy = read_only_policy(&control.dir, MAX_FILE_BYTES + 4096)?;
    let result = run_read_only(&policy, &control.target, READ_ALL_CMD).await?;
    match result.exit_code {
        Some(0) => Ok(result.stdout),
        Some(2) => Err(SandboxError::NotFound),
        Some(3) => Err(SandboxError::NotAFile),
        _ => Err(SandboxError::Failed),
    }
}

/// Create or replace a text file inside bubblewrap.
pub async fn write(path: &Path, content: &str) -> Result<(), SandboxError> {
    store(path, content, false).await
}

/// Create a text file that does not already exist. Used by apply_patch Add File.
pub async fn create(path: &Path, content: &str) -> Result<(), SandboxError> {
    store(path, content, true).await
}

/// Search workspace text with the ripgrep library.
///
/// The search does not spawn `rg` and does not enter bubblewrap.
/// It reads only the requested path. A symlink that leaves that path is skipped.
pub async fn grep(
    path: &Path,
    pattern: &str,
    glob: Option<&str>,
) -> Result<GrepResult, SandboxError> {
    validate_grep_inputs(pattern, glob)?;
    let path = path.to_path_buf();
    let pattern = pattern.to_string();
    let glob = glob.map(str::to_string);
    tokio::task::spawn_blocking(move || search::find(&path, &pattern, glob.as_deref()))
        .await
        .map_err(|_| SandboxError::Failed)?
}

/// Search workspace text with the ripgrep library.
///
/// Same search as [`grep`]. The name stays for callers that select host mode.
pub fn grep_host(
    path: &Path,
    pattern: &str,
    glob: Option<&str>,
) -> Result<GrepResult, SandboxError> {
    validate_grep_inputs(pattern, glob)?;
    search::find(path, pattern, glob)
}

/// Delete one file inside bubblewrap.
pub async fn delete(path: &Path) -> Result<(), SandboxError> {
    ensure_available()?;
    let parent = parent_dir(path)?;
    let control = Control::create(path, None, None)?;
    let policy = policy(&control.dir, Some(parent), 4096)?;
    let result = run(&policy, DELETE_CMD).await?;
    match result.exit_code {
        Some(0) => Ok(()),
        Some(2) => Err(SandboxError::NotFound),
        Some(3) => Err(SandboxError::NotAFile),
        _ => Err(SandboxError::Failed),
    }
}

/// One finished shell command.
#[derive(Debug, PartialEq, Eq)]
pub struct ShellOutput {
    /// Process exit code.
    pub exit_code: i32,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
    /// `true` when stdout or stderr hit [`MAX_SHELL_OUTPUT`].
    pub truncated: bool,
}

/// Refuse `command` when it would wipe `/`, the workspace, or a path outside
/// `cwd`. The process does not start.
pub use command::check_command;
pub use command::command_pushes;

/// Whether a host-shell command needs a destructive approval ask.
pub use command::needs_destructive_ask;

/// Run `command` with `sh -c` inside bubblewrap.
///
/// The working directory is `cwd`, and that directory is the only writable
/// root. Network stays off. A missing `bwrap` returns an error and does not
/// run the command. A destructive command returns an error and does not run.
///
/// When `bins` allows `docker`, one `docker` command with an allowlisted
/// subcommand runs on the host. The sandbox does not receive the socket.
/// `build` uses `cwd` as its context. `run` mounts only `cwd` and sets the
/// container network to `none`. Any other `docker` form returns an error.
pub async fn shell(
    cwd: &Path,
    command: &str,
    bins: &HostBins,
) -> Result<ShellOutput, SandboxError> {
    shell_when(
        WorkspaceBubblewrapSandbox.is_available(),
        cwd,
        command,
        bins,
    )
    .await
}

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
fn rustc_sysroot() -> Option<PathBuf> {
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

fn toolchain_mount(sysroot: Option<&Path>, cwd: &Path) -> Vec<PathBuf> {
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

async fn shell_when(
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

async fn store(path: &Path, content: &str, create_only: bool) -> Result<(), SandboxError> {
    write_when(BubblewrapSandbox.is_available(), path, content, create_only).await
}

async fn write_when(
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

fn ensure_available() -> Result<(), SandboxError> {
    gate(WorkspaceBubblewrapSandbox.is_available())
}

fn gate(available: bool) -> Result<(), SandboxError> {
    if available {
        Ok(())
    } else {
        Err(SandboxError::Unavailable)
    }
}

fn background_error(error: SandyError) -> SandboxError {
    match error {
        SandyError::InvalidPolicy(_) => SandboxError::InvalidProcess,
        SandyError::Unavailable(_) => SandboxError::Unavailable,
        SandyError::SpawnFailed(_) | SandyError::Io(_) => SandboxError::ProcessFailed,
        SandyError::TimedOut(_) => SandboxError::ProcessTimedOut,
        SandyError::OutputLimitExceeded(_) => SandboxError::ProcessOutputTooLarge,
    }
}

fn writable_ancestor(path: &Path) -> Result<PathBuf, SandboxError> {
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

fn parent_dir(path: &Path) -> Result<&Path, SandboxError> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or(SandboxError::InvalidPath)
}

fn policy(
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

fn read_only_policy(cwd: &Path, max_output_bytes: usize) -> Result<ExecPolicy, SandboxError> {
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

async fn run(policy: &ExecPolicy, command: &str) -> Result<ExecResult, SandboxError> {
    match BubblewrapSandbox.run_shell(policy, command, TIMEOUT).await {
        Ok(result) => Ok(result),
        Err(SandyError::OutputLimitExceeded(_)) => Err(SandboxError::FileTooLarge),
        Err(_) => Err(SandboxError::Failed),
    }
}

async fn run_read_only(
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

fn parse_listing(stdout: &str, max_entries: usize) -> Listing {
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

struct Control {
    dir: PathBuf,
    target: PathBuf,
}

impl Control {
    fn create(path: &Path, body: Option<&str>, depth: Option<usize>) -> Result<Self, SandboxError> {
        let target = normalize_path(path)?;
        Self::create_for_target(target, body, depth, None)
    }

    fn create_existing(path: &Path, depth: Option<usize>) -> Result<Self, SandboxError> {
        let target = path.canonicalize().map_err(|_| SandboxError::NotFound)?;
        Self::create_for_target(target, None, depth, None)
    }

    fn create_read(path: &Path, start: u64, count: u64) -> Result<Self, SandboxError> {
        let target = path.canonicalize().map_err(|_| SandboxError::NotFound)?;
        Self::create_for_target(target, None, None, Some((start, count)))
    }

    fn create_for_target(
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

fn normalize_path(path: &Path) -> Result<PathBuf, SandboxError> {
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

fn path_bytes(path: &Path) -> Result<Vec<u8>, SandboxError> {
    if !path.is_absolute() {
        return Err(SandboxError::InvalidPath);
    }
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    if bytes.is_empty() || bytes.contains(&0) || bytes.contains(&b'\n') {
        return Err(SandboxError::InvalidPath);
    }
    Ok(bytes.to_vec())
}

fn fresh_dir() -> Result<PathBuf, SandboxError> {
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

fn control_root() -> PathBuf {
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

fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), SandboxError> {
    std::fs::write(path, bytes).map_err(|_| SandboxError::Failed)
}

fn validate_grep_inputs(pattern: &str, glob: Option<&str>) -> Result<(), SandboxError> {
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

fn parse_read_window(stdout: &str, stderr: &str, start: u64) -> ReadWindow {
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

fn select_line_window<R: std::io::BufRead>(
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

fn io_message(err: &std::io::Error) -> SandboxError {
    match err.kind() {
        std::io::ErrorKind::NotFound => SandboxError::NotFound,
        _ => SandboxError::Failed,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir() -> TempDir {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = control_root().join(format!("harn-sandbox-test-{}-{n}", std::process::id()));
        match std::fs::create_dir_all(&path) {
            Ok(()) => TempDir(path),
            Err(err) => panic!("temp dir: {err}"),
        }
    }

    fn read_text(path: &Path) -> String {
        match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) => panic!("read: {err}"),
        }
    }

    #[test]
    fn target_path_uses_a_canonical_parent() {
        let dir = temp_dir();
        let nested = dir.0.join("nested");
        if let Err(error) = std::fs::create_dir(&nested) {
            panic!("nested dir: {error}");
        }
        let normalized = match normalize_path(&nested.join("..").join("note.txt")) {
            Ok(path) => path,
            Err(error) => panic!("normalize: {error}"),
        };
        let parent = match dir.0.canonicalize() {
            Ok(path) => path,
            Err(error) => panic!("canonical parent: {error}"),
        };
        assert_eq!(normalized, parent.join("note.txt"));
    }

    #[tokio::test]
    async fn write_creates_a_missing_parent() {
        if !crate::WorkspaceBubblewrapSandbox.is_available() {
            return;
        }
        let dir = temp_dir();
        let file = dir.0.join("notes/release/checklist.md");
        if let Err(error) = write(&file, "one\n").await {
            panic!("write: {error}");
        }
        assert_eq!(read_text(&file), "one\n");
    }

    #[tokio::test]
    async fn closed_gate_does_not_change_the_file() {
        let dir = temp_dir();
        let file = dir.0.join("note.txt");
        match std::fs::write(&file, "before") {
            Ok(()) => {}
            Err(err) => panic!("fixture: {err}"),
        }
        let err = match write_when(false, &file, "after", false).await {
            Ok(()) => panic!("write ran with the gate closed"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "sandbox unavailable");
        assert_eq!(read_text(&file), "before");
    }

    #[tokio::test]
    async fn missing_bwrap_does_not_change_the_file() {
        if BubblewrapSandbox.is_available() {
            return;
        }
        let dir = temp_dir();
        let file = dir.0.join("note.txt");
        match std::fs::write(&file, "before") {
            Ok(()) => {}
            Err(err) => panic!("fixture: {err}"),
        }
        let err = match write(&file, "after").await {
            Ok(()) => panic!("write ran without bwrap"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "sandbox unavailable");
        assert_eq!(read_text(&file), "before");
    }

    #[tokio::test]
    async fn read_and_write_round_trip_when_bwrap_is_present() {
        if !BubblewrapSandbox.is_available() {
            return;
        }
        let dir = temp_dir();
        let file = dir.0.join("note.txt");
        match write(&file, "after\n").await {
            Ok(()) => {}
            Err(err) => panic!("write: {err}"),
        }
        let window = match read(&file, 1, 200).await {
            Ok(window) => window,
            Err(err) => panic!("read: {err}"),
        };
        assert_eq!(window.text, "after\n");
        assert_eq!(window.start, 1);
        assert_eq!(window.lines, 1);
        assert_eq!(window.next, None);
        assert_eq!(read_text(&file), "after\n");
    }

    #[tokio::test]
    async fn read_window_returns_a_slice_when_bwrap_is_present() {
        if !BubblewrapSandbox.is_available() {
            return;
        }
        let dir = temp_dir();
        let file = dir.0.join("lines.txt");
        match write(&file, "one\ntwo\nthree\nfour\n").await {
            Ok(()) => {}
            Err(err) => panic!("write: {err}"),
        }
        let window = match read(&file, 2, 2).await {
            Ok(window) => window,
            Err(err) => panic!("read: {err}"),
        };
        assert_eq!(window.text, "two\nthree\n");
        assert_eq!(window.start, 2);
        assert_eq!(window.lines, 2);
        assert_eq!(window.next, Some(4));
    }

    #[tokio::test]
    async fn grep_finds_matches_without_a_host_rg_binary() {
        let dir = temp_dir();
        let file = dir.0.join("note.txt");
        if let Err(err) = std::fs::write(&file, "alpha\nbeta alpha\ngamma\n") {
            panic!("fixture: {err}");
        }
        let result = match grep(&dir.0, "alpha", None).await {
            Ok(result) => result,
            Err(err) => panic!("grep: {err}"),
        };
        assert_eq!(result.matches.len(), 2);
        assert_eq!(result.matches[0].line, 1);
        assert_eq!(result.matches[0].text, "alpha");
        assert_eq!(result.matches[1].line, 2);
        assert!(!result.truncated);
    }

    #[tokio::test]
    async fn grep_skips_a_symlink_that_leaves_the_root() {
        let dir = temp_dir();
        let outside = temp_dir();
        if let Err(err) = std::fs::write(dir.0.join("note.txt"), "needle-inside\n") {
            panic!("fixture: {err}");
        }
        if let Err(err) = std::fs::write(outside.0.join("secret.txt"), "needle-secret\n") {
            panic!("fixture: {err}");
        }
        if let Err(err) =
            std::os::unix::fs::symlink(outside.0.join("secret.txt"), dir.0.join("link.txt"))
        {
            panic!("symlink: {err}");
        }
        let result = match grep(&dir.0, "needle", None).await {
            Ok(result) => result,
            Err(err) => panic!("grep: {err}"),
        };
        assert_eq!(result.matches.len(), 1, "{result:?}");
        assert_eq!(result.matches[0].text, "needle-inside");
    }

    #[tokio::test]
    async fn grep_glob_keeps_only_matching_files() {
        let dir = temp_dir();
        if let Err(err) = std::fs::write(dir.0.join("keep.txt"), "alpha\n") {
            panic!("fixture: {err}");
        }
        if let Err(err) = std::fs::write(dir.0.join("skip.rs"), "alpha\n") {
            panic!("fixture: {err}");
        }
        let result = match grep(&dir.0, "alpha", Some("*.txt")).await {
            Ok(result) => result,
            Err(err) => panic!("grep: {err}"),
        };
        assert_eq!(result.matches.len(), 1, "{result:?}");
        assert!(result.matches[0].path.ends_with("keep.txt"), "{result:?}");
    }

    #[tokio::test]
    async fn grep_refuses_the_host_root() {
        let err = match grep(Path::new("/"), "alpha", None).await {
            Ok(_) => panic!("searched /"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "invalid path");
    }

    #[tokio::test]
    async fn list_round_trip_when_bwrap_is_present() {
        if !WorkspaceBubblewrapSandbox.is_available() {
            return;
        }
        let dir = temp_dir();
        if let Err(error) = std::fs::write(dir.0.join("note.txt"), "text") {
            panic!("fixture: {error}");
        }
        let listing = match list(&dir.0, 0).await {
            Ok(listing) => listing,
            Err(error) => panic!("list: {error}"),
        };
        let parent = match dir.0.canonicalize() {
            Ok(path) => path,
            Err(error) => panic!("canonical parent: {error}"),
        };
        assert!(
            listing
                .entries
                .iter()
                .any(|entry| entry.path == parent.join("note.txt") && !entry.is_dir)
        );
    }

    #[tokio::test]
    async fn list_accepts_a_target_that_contains_the_control_directory() {
        if !WorkspaceBubblewrapSandbox.is_available() {
            return;
        }
        let target = control_root()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| panic!("control root has no parent"));
        if let Err(error) = std::fs::create_dir_all(&target) {
            panic!("target: {error}");
        }

        if let Err(error) = list(&target, 0).await {
            panic!("list: {error}");
        }
    }

    #[tokio::test]
    async fn closed_gate_does_not_run_the_command() {
        let dir = temp_dir();
        let marker = dir.0.join("ran");
        let err = match shell_when(false, &dir.0, "touch ran", &HostBins::docker()).await {
            Ok(_) => panic!("shell ran with the gate closed"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "sandbox unavailable");
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn missing_bwrap_does_not_run_the_command() {
        if BubblewrapSandbox.is_available() {
            return;
        }
        let dir = temp_dir();
        let marker = dir.0.join("ran");
        let err = match shell(&dir.0, "touch ran", &HostBins::docker()).await {
            Ok(_) => panic!("shell ran without bwrap"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "sandbox unavailable");
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn echo_round_trip_when_bwrap_is_present() {
        if !BubblewrapSandbox.is_available() {
            return;
        }
        let dir = temp_dir();
        let output = match shell(&dir.0, "echo hello", &HostBins::docker()).await {
            Ok(output) => output,
            Err(err) => panic!("shell: {err}"),
        };
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout, "hello\n");
        assert!(!output.truncated);
    }

    #[tokio::test]
    async fn cargo_test_runs_inside_the_sandbox() {
        if !BubblewrapSandbox.is_available() {
            return;
        }
        if rustc_sysroot().is_none() {
            return;
        }
        let dir = temp_dir();
        std::fs::write(
            dir.0.join("Cargo.toml"),
            "[package]\nname = \"add\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap_or_else(|error| panic!("manifest: {error:?}"));
        std::fs::create_dir(dir.0.join("src")).unwrap_or_else(|error| panic!("src: {error:?}"));
        std::fs::write(
            dir.0.join("src/lib.rs"),
            "pub fn add(left: i32, right: i32) -> i32 { left + right }\n\
#[test]\nfn adds() { assert_eq!(add(1, -2), -1); }\n",
        )
        .unwrap_or_else(|error| panic!("lib: {error:?}"));
        let output = match shell(&dir.0, "cargo test --offline --quiet", &HostBins::none()).await {
            Ok(output) => output,
            Err(err) => panic!("shell: {err}"),
        };
        assert_eq!(output.exit_code, 0, "{}", output.stderr);
    }

    #[tokio::test]
    async fn shell_cannot_read_a_sibling_directory() {
        if !WorkspaceBubblewrapSandbox.is_available() {
            return;
        }
        let parent = temp_dir();
        let workspace = parent.0.join("workspace");
        let sibling = parent.0.join("sibling.txt");
        match std::fs::create_dir(&workspace) {
            Ok(()) => {}
            Err(error) => panic!("workspace: {error}"),
        }
        match std::fs::write(&sibling, "secret") {
            Ok(()) => {}
            Err(error) => panic!("sibling: {error}"),
        }
        let output = match shell(&workspace, "cat ../sibling.txt", &HostBins::docker()).await {
            Ok(output) => output,
            Err(error) => panic!("shell: {error}"),
        };
        assert_ne!(output.exit_code, 0);
        assert!(!output.stdout.contains("secret"));
    }

    #[tokio::test]
    async fn destructive_command_does_not_run() {
        let dir = temp_dir();
        let marker = dir.0.join("kept.txt");
        match std::fs::write(&marker, "kept") {
            Ok(()) => {}
            Err(err) => panic!("fixture: {err}"),
        }
        let err = match shell(&dir.0, "rm -rf --no-preserve-root /", &HostBins::docker()).await {
            Ok(_) => panic!("destructive command ran"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "destructive command");
        assert_eq!(read_text(&marker), "kept");
    }

    #[tokio::test]
    async fn refused_docker_does_not_need_bubblewrap() {
        let dir = temp_dir();
        let err = match shell_when(
            false,
            &dir.0,
            "docker run --privileged alpine",
            &HostBins::docker(),
        )
        .await
        {
            Ok(_) => panic!("privileged docker ran"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "docker command refused");
    }

    #[tokio::test]
    async fn disabled_docker_stays_behind_the_sandbox_gate() {
        let dir = temp_dir();
        let err = match shell_when(false, &dir.0, "docker version", &HostBins::none()).await {
            Ok(_) => panic!("docker ran with the gate closed"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "sandbox unavailable");
    }

    #[tokio::test]
    async fn docker_background_is_refused() {
        let dir = temp_dir();
        let err = match start_background(&dir.0, "docker version", &HostBins::docker()).await {
            Ok(_) => panic!("docker background started"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "docker background is refused");
    }
}
