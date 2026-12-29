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

mod control_path;
mod policy_background;

#[cfg(test)]
use control_path::{control_root, normalize_path};
use control_path::{io_message, parse_read_window, select_line_window, validate_grep_inputs};
use policy_background::{
    ensure_available, parent_dir, policy, read_only_policy, run, run_read_only, shell_when, store,
};
pub use policy_background::{list, list_capped, start_background};
#[cfg(test)]
use policy_background::{rustc_sysroot, write_when};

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

struct Control {
    dir: PathBuf,
    target: PathBuf,
}

#[cfg(test)]
mod tests;
