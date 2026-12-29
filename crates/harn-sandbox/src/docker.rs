//! Host broker for one allowlisted program.
//!
//! The Docker socket stays on the host. Bubblewrap does not mount it.
//! A refused command does not start. `docker run` mounts only the workspace
//! and sets the container network to `none`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use super::SandboxError;
use crate::ShellOutput;
use crate::command;

const INVALID_BIN: &str = "invalid host bin";
const MAX_WORDS: usize = 64;
const MAX_VALUE: usize = 4096;

/// Programs the broker may run on the host.
///
/// `docker` is the only name. The broker executes `docker` from `PATH`.
/// It does not execute a path supplied by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostBins {
    names: Vec<String>,
}

impl HostBins {
    /// No host program. Every command stays inside bubblewrap.
    pub fn none() -> Self {
        Self { names: Vec::new() }
    }

    /// Allow the `docker` policy.
    pub fn docker() -> Self {
        Self {
            names: vec!["docker".to_string()],
        }
    }

    /// Accept base names that have a host policy.
    ///
    /// An empty list is valid. A repeated name or an unknown name is an error.
    pub fn parse<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Self, &'static str> {
        let mut accepted = Vec::new();
        for name in names {
            let name = name.trim();
            if name != "docker" || accepted.iter().any(|item: &String| item == name) {
                return Err(INVALID_BIN);
            }
            if accepted.len() == 8 {
                return Err(INVALID_BIN);
            }
            accepted.push(name.to_string());
        }
        Ok(Self { names: accepted })
    }

    /// Whether `name` may run on the host.
    pub fn allows(&self, name: &str) -> bool {
        self.names.iter().any(|item| item == name)
    }

    /// Configured base names, in the order they were accepted.
    pub fn names(&self) -> &[String] {
        &self.names
    }
}

pub(crate) struct Plan {
    args: Vec<String>,
    container: Option<String>,
}

pub(crate) struct Limits {
    pub(crate) timeout: Duration,
    pub(crate) max_output: usize,
}

/// Return a host plan when `script` is one allowed `docker` command.
///
/// `Ok(None)` means the command stays in the sandbox. A policy failure
/// does not fall through to the sandbox.
pub(crate) fn prepare(
    cwd: &Path,
    script: &str,
    bins: &HostBins,
) -> Result<Option<Plan>, SandboxError> {
    let Some(words) = command::single_command(script) else {
        return Ok(None);
    };
    let Some(program) = words.first() else {
        return Ok(None);
    };
    let name = base_name(program);
    if !bins.allows(name) {
        return Ok(None);
    }
    if words.len() > MAX_WORDS || name != "docker" {
        return Err(SandboxError::DockerRefused);
    }
    plan_docker(cwd, &words[1..]).map(Some)
}

pub(crate) async fn execute(
    cwd: &Path,
    plan: &Plan,
    program: &Path,
    limits: Limits,
) -> Result<ShellOutput, SandboxError> {
    let config = ConfigDir::create()?;
    let _cleanup = ContainerCleanup {
        program: program.to_path_buf(),
        cwd: cwd.to_path_buf(),
        config: config.0.clone(),
        name: plan.container.clone(),
    };
    let result = capture(program, cwd, &config.0, &plan.args, &limits).await;
    if let Some(name) = &plan.container {
        let cleanup = Limits {
            timeout: Duration::from_secs(5),
            max_output: 4096,
        };
        let _ = capture(
            program,
            cwd,
            &config.0,
            &["kill".to_string(), name.clone()],
            &cleanup,
        )
        .await;
        let _ = capture(
            program,
            cwd,
            &config.0,
            &["rm".to_string(), "-f".to_string(), name.clone()],
            &cleanup,
        )
        .await;
    }
    let output = result?;
    let exit_code = output.status.code().ok_or(SandboxError::DockerFailed)?;
    Ok(ShellOutput {
        exit_code,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        truncated: false,
    })
}

fn plan_docker(cwd: &Path, args: &[String]) -> Result<Plan, SandboxError> {
    let Some(subcommand) = args.first() else {
        return Err(SandboxError::DockerRefused);
    };
    if subcommand.starts_with('-') {
        return Err(SandboxError::DockerRefused);
    }
    match subcommand.as_str() {
        "version" => plan_query("version", VERSION, &args[1..], cwd),
        "ps" => plan_query("ps", PS, &args[1..], cwd),
        "images" => plan_query("images", IMAGES, &args[1..], cwd),
        "build" => plan_build(cwd, &args[1..]),
        "run" => plan_run(cwd, &args[1..]),
        _ => Err(SandboxError::DockerRefused),
    }
}

fn plan_query(name: &str, opts: &[Opt], args: &[String], cwd: &Path) -> Result<Plan, SandboxError> {
    let (flags, positionals) = parse_opts(args, opts)?;
    if !positionals.is_empty() {
        return Err(SandboxError::DockerRefused);
    }
    let mut planned = vec![name.to_string()];
    push_flags(&mut planned, cwd, &flags)?;
    Ok(Plan {
        args: planned,
        container: None,
    })
}

fn plan_build(cwd: &Path, args: &[String]) -> Result<Plan, SandboxError> {
    let (flags, positionals) = parse_opts(args, BUILD)?;
    match positionals {
        [] => {}
        [one] if one == "." => {}
        _ => return Err(SandboxError::DockerRefused),
    }
    if flags.iter().any(|flag| flag.long == "pull") {
        return Err(SandboxError::DockerRefused);
    }
    let mut planned = vec!["build".to_string(), "--network=none".to_string()];
    push_flags(&mut planned, cwd, &flags)?;
    planned.push(cwd_arg(cwd)?);
    Ok(Plan {
        args: planned,
        container: None,
    })
}

fn plan_run(cwd: &Path, args: &[String]) -> Result<Plan, SandboxError> {
    let (flags, positionals) = parse_opts(args, RUN)?;
    let Some((image, command)) = positionals.split_first() else {
        return Err(SandboxError::DockerRefused);
    };
    if !valid_image(image) {
        return Err(SandboxError::DockerRefused);
    }
    if command.iter().any(|arg| !valid_command_arg(arg)) {
        return Err(SandboxError::DockerRefused);
    }
    if container_wipes(cwd, &flags, command) {
        return Err(SandboxError::DockerRefused);
    }
    let source = mount_source(cwd)?;
    let name = container_name();
    let flags: Vec<Parsed> = flags
        .into_iter()
        .filter(|flag| flag.long != "user")
        .collect();
    let mut planned = vec![
        "run".to_string(),
        "--rm".to_string(),
        "--network=none".to_string(),
        "--cap-drop=ALL".to_string(),
        "--security-opt=no-new-privileges".to_string(),
        "--pids-limit=256".to_string(),
        "--memory=512m".to_string(),
        "--user".to_string(),
        host_user(),
        "--name".to_string(),
        name.clone(),
        "--workdir".to_string(),
        "/workspace".to_string(),
        "--mount".to_string(),
        format!("type=bind,src={source},dst=/workspace"),
    ];
    for relative in [".git/hooks", ".git/config", ".git/config.worktree"] {
        let host = cwd.join(relative);
        if host.is_file() || host.is_dir() {
            let host = path_text(&host)?;
            planned.push("--mount".to_string());
            planned.push(format!(
                "type=bind,src={host},dst=/workspace/{relative},readonly"
            ));
        }
    }
    push_flags(&mut planned, cwd, &flags)?;
    planned.push(image.to_string());
    planned.extend(command.iter().cloned());
    Ok(Plan {
        args: planned,
        container: Some(name),
    })
}

fn container_wipes(cwd: &Path, flags: &[Parsed], command: &[String]) -> bool {
    let mut words = Vec::new();
    if flags
        .iter()
        .filter(|flag| flag.long == "entrypoint")
        .count()
        > 1
    {
        return true;
    }
    if let Some(entrypoint) = flags.iter().rfind(|flag| flag.long == "entrypoint") {
        let Some(value) = entrypoint.value.clone() else {
            return true;
        };
        words.push(value);
    }
    words.extend(command.iter().cloned());
    !words.is_empty() && command::command_wipes(cwd, &words)
}

fn push_flags(args: &mut Vec<String>, cwd: &Path, flags: &[Parsed]) -> Result<(), SandboxError> {
    for flag in flags {
        args.push(format!("--{}", flag.long));
        if let Some(value) = &flag.value {
            args.push(accept_value(flag.long, value, cwd)?);
        }
    }
    Ok(())
}

fn accept_value(long: &str, value: &str, cwd: &Path) -> Result<String, SandboxError> {
    let accepted = match long {
        "format" | "filter" => true,
        "last" => value.len() <= 8 && value.chars().all(|ch| ch.is_ascii_digit()),
        "tag" => valid_image(value),
        "file" => {
            return command::workspace_file(cwd, value)
                .and_then(|path| path.to_str().map(str::to_string))
                .ok_or(SandboxError::DockerRefused);
        }
        "target" => valid_target(value),
        "build-arg" => valid_assignment(value, true),
        "label" => valid_assignment(value, false),
        "platform" => valid_platform(value),
        "progress" => matches!(value, "auto" | "plain" | "tty" | "quiet"),
        "pull" => false,
        "entrypoint" => value.len() <= 256 && !value.contains(','),
        "env" => valid_env(value),
        "user" => valid_user(value),
        _ => false,
    };
    if accepted {
        Ok(value.to_string())
    } else {
        Err(SandboxError::DockerRefused)
    }
}

struct Opt {
    long: &'static str,
    short: Option<char>,
    value: bool,
}

struct Parsed {
    long: &'static str,
    value: Option<String>,
}

const VERSION: &[Opt] = &[Opt {
    long: "format",
    short: Some('f'),
    value: true,
}];

const PS: &[Opt] = &[
    Opt {
        long: "all",
        short: Some('a'),
        value: false,
    },
    Opt {
        long: "filter",
        short: Some('f'),
        value: true,
    },
    Opt {
        long: "format",
        short: None,
        value: true,
    },
    Opt {
        long: "last",
        short: Some('n'),
        value: true,
    },
    Opt {
        long: "latest",
        short: Some('l'),
        value: false,
    },
    Opt {
        long: "quiet",
        short: Some('q'),
        value: false,
    },
    Opt {
        long: "no-trunc",
        short: None,
        value: false,
    },
    Opt {
        long: "size",
        short: Some('s'),
        value: false,
    },
];

const IMAGES: &[Opt] = &[
    Opt {
        long: "all",
        short: Some('a'),
        value: false,
    },
    Opt {
        long: "filter",
        short: Some('f'),
        value: true,
    },
    Opt {
        long: "format",
        short: None,
        value: true,
    },
    Opt {
        long: "quiet",
        short: Some('q'),
        value: false,
    },
    Opt {
        long: "digests",
        short: None,
        value: false,
    },
    Opt {
        long: "no-trunc",
        short: None,
        value: false,
    },
];

const BUILD: &[Opt] = &[
    Opt {
        long: "tag",
        short: Some('t'),
        value: true,
    },
    Opt {
        long: "file",
        short: Some('f'),
        value: true,
    },
    Opt {
        long: "target",
        short: None,
        value: true,
    },
    Opt {
        long: "build-arg",
        short: None,
        value: true,
    },
    Opt {
        long: "label",
        short: None,
        value: true,
    },
    Opt {
        long: "platform",
        short: None,
        value: true,
    },
    Opt {
        long: "progress",
        short: None,
        value: true,
    },
    Opt {
        long: "pull",
        short: None,
        value: false,
    },
    Opt {
        long: "no-cache",
        short: None,
        value: false,
    },
    Opt {
        long: "quiet",
        short: Some('q'),
        value: false,
    },
    Opt {
        long: "rm",
        short: None,
        value: false,
    },
];

const RUN: &[Opt] = &[
    Opt {
        long: "rm",
        short: None,
        value: false,
    },
    Opt {
        long: "read-only",
        short: None,
        value: false,
    },
    Opt {
        long: "quiet",
        short: Some('q'),
        value: false,
    },
    Opt {
        long: "entrypoint",
        short: None,
        value: true,
    },
    Opt {
        long: "env",
        short: Some('e'),
        value: true,
    },
    Opt {
        long: "label",
        short: Some('l'),
        value: true,
    },
    Opt {
        long: "platform",
        short: None,
        value: true,
    },
    Opt {
        long: "pull",
        short: None,
        value: true,
    },
    Opt {
        long: "user",
        short: Some('u'),
        value: true,
    },
];

fn parse_opts<'a>(
    args: &'a [String],
    opts: &[Opt],
) -> Result<(Vec<Parsed>, &'a [String]), SandboxError> {
    let mut index = 0;
    let mut parsed = Vec::new();
    while index < args.len() {
        if parsed.len() == 32 {
            return Err(SandboxError::DockerRefused);
        }
        let arg = args[index].as_str();
        if arg == "--" {
            return Ok((parsed, &args[index + 1..]));
        }
        if arg == "-" || !arg.starts_with('-') {
            return Ok((parsed, &args[index..]));
        }
        if let Some(body) = arg.strip_prefix("--") {
            parsed.push(parse_long(body, args, opts, &mut index)?);
            index += 1;
            continue;
        }
        parsed.extend(parse_short(arg, args, opts, &mut index)?);
        index += 1;
    }
    Ok((parsed, &[]))
}

fn parse_long(
    body: &str,
    args: &[String],
    opts: &[Opt],
    index: &mut usize,
) -> Result<Parsed, SandboxError> {
    let (name, inline) = match body.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (body, None),
    };
    let Some(opt) = opts.iter().find(|item| item.long == name) else {
        return Err(SandboxError::DockerRefused);
    };
    if opt.value {
        let value = if let Some(value) = inline {
            value.to_string()
        } else {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or(SandboxError::DockerRefused)?
        };
        if !valid_flag_value(&value) {
            return Err(SandboxError::DockerRefused);
        }
        return Ok(Parsed {
            long: opt.long,
            value: Some(value),
        });
    }
    if inline.is_some() {
        return Err(SandboxError::DockerRefused);
    }
    Ok(Parsed {
        long: opt.long,
        value: None,
    })
}

fn parse_short(
    arg: &str,
    args: &[String],
    opts: &[Opt],
    index: &mut usize,
) -> Result<Vec<Parsed>, SandboxError> {
    let body = arg.strip_prefix('-').ok_or(SandboxError::DockerRefused)?;
    let mut chars = body.chars();
    let Some(first) = chars.next() else {
        return Err(SandboxError::DockerRefused);
    };
    let rest: String = chars.collect();
    let Some(opt) = opts.iter().find(|item| item.short == Some(first)) else {
        return Err(SandboxError::DockerRefused);
    };
    if opt.value {
        let value = if rest.is_empty() {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or(SandboxError::DockerRefused)?
        } else {
            rest
        };
        if !valid_flag_value(&value) {
            return Err(SandboxError::DockerRefused);
        }
        return Ok(vec![Parsed {
            long: opt.long,
            value: Some(value),
        }]);
    }
    if rest.is_empty() {
        return Ok(vec![Parsed {
            long: opt.long,
            value: None,
        }]);
    }
    let mut cluster = String::new();
    cluster.push(first);
    cluster.push_str(&rest);
    let mut parsed = Vec::new();
    for ch in cluster.chars() {
        let Some(item) = opts
            .iter()
            .find(|item| item.short == Some(ch) && !item.value)
        else {
            return Err(SandboxError::DockerRefused);
        };
        parsed.push(Parsed {
            long: item.long,
            value: None,
        });
    }
    Ok(parsed)
}

fn valid_flag_value(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_VALUE && !value.starts_with('-') && !has_control(value)
}

fn valid_command_arg(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_VALUE && !has_control(value)
}

fn has_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

fn valid_image(image: &str) -> bool {
    let Some(first) = image.chars().next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && image.len() <= 512
        && !image.contains("..")
        && image
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '/' | '-' | '@'))
}

fn valid_target(value: &str) -> bool {
    let Some(first) = value.chars().next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && value.len() <= 128
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}

fn valid_platform(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '_' | '-' | '.'))
}

fn valid_assignment(value: &str, require_value: bool) -> bool {
    let Some((key, rest)) = value.split_once('=') else {
        return false;
    };
    if require_value && rest.is_empty() {
        return false;
    }
    valid_name(key)
}

fn valid_env(value: &str) -> bool {
    match value.split_once('=') {
        Some((key, _)) => valid_name(key),
        None => valid_name(value),
    }
}

fn valid_name(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(ch) if ch == '_' || ch.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn valid_user(value: &str) -> bool {
    if value == "0" || value.eq_ignore_ascii_case("root") || value.starts_with("0:") {
        return false;
    }
    let numeric = !value.is_empty()
        && value.matches(':').count() <= 1
        && value
            .split(':')
            .all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()));
    numeric || valid_name(value)
}

fn cwd_arg(cwd: &Path) -> Result<String, SandboxError> {
    path_text(cwd)
}

fn mount_source(cwd: &Path) -> Result<String, SandboxError> {
    let text = path_text(cwd)?;
    if text.contains(',') || text.contains('=') || text.contains(':') {
        return Err(SandboxError::InvalidPath);
    }
    Ok(text)
}

fn path_text(cwd: &Path) -> Result<String, SandboxError> {
    let Some(text) = cwd.to_str() else {
        return Err(SandboxError::InvalidPath);
    };
    if text.is_empty() || has_control(text) {
        return Err(SandboxError::InvalidPath);
    }
    Ok(text.to_string())
}

fn host_user() -> String {
    let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        text.lines().find_map(|line| {
            let rest = line.strip_prefix(name)?;
            rest.split_whitespace().next().map(str::to_string)
        })
    };
    match (field("Uid:"), field("Gid:")) {
        (Some(uid), Some(gid)) => format!("{uid}:{gid}"),
        _ => "65534:65534".to_string(),
    }
}

fn container_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("harn-{}-{n}", std::process::id())
}

fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

struct ContainerCleanup {
    program: PathBuf,
    cwd: PathBuf,
    config: PathBuf,
    name: Option<String>,
}

impl Drop for ContainerCleanup {
    fn drop(&mut self) {
        let Some(name) = self.name.take() else {
            return;
        };
        let _ = std::process::Command::new(&self.program)
            .args(["rm", "-f", &name])
            .current_dir(&self.cwd)
            .env_clear()
            .env("PATH", child_path())
            .env("DOCKER_CONFIG", &self.config)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

struct ConfigDir(PathBuf);

impl ConfigDir {
    fn create() -> Result<Self, SandboxError> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("harn-docker-{}-{nanos}-{n}", std::process::id()));
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .create(&path)
            .map_err(|_| SandboxError::DockerFailed)?;
        Ok(Self(path))
    }
}

impl Drop for ConfigDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn child_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| {
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string()
    })
}

async fn capture(
    program: &Path,
    cwd: &Path,
    config_dir: &Path,
    args: &[String],
    limits: &Limits,
) -> Result<std::process::Output, SandboxError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", child_path())
        .env("DOCKER_CONFIG", config_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = None;
    for attempt in 0..5 {
        match cmd.spawn() {
            Ok(spawned) => {
                child = Some(spawned);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(SandboxError::DockerUnavailable);
            }
            // A just-written stand-in for `docker` can still be busy to execute.
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 4 => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(_) => return Err(SandboxError::DockerFailed),
        }
    }
    let mut child = child.ok_or(SandboxError::DockerFailed)?;
    let mut stdout = child.stdout.take().ok_or(SandboxError::DockerFailed)?;
    let mut stderr = child.stderr.take().ok_or(SandboxError::DockerFailed)?;
    let max_output = limits.max_output;
    let run = async {
        let (stdout, stderr) = tokio::try_join!(
            read_bounded(&mut stdout, max_output),
            read_bounded(&mut stderr, max_output),
        )?;
        let status = child.wait().await.map_err(|_| SandboxError::DockerFailed)?;
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    };
    match tokio::time::timeout(limits.timeout, run).await {
        Ok(result) => result,
        Err(_) => Err(SandboxError::TimedOut),
    }
}

async fn read_bounded<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_output: usize,
) -> Result<Vec<u8>, SandboxError> {
    let mut output = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let count = reader
            .read(&mut chunk)
            .await
            .map_err(|_| SandboxError::DockerFailed)?;
        if count == 0 {
            return Ok(output);
        }
        let room = max_output.saturating_sub(output.len());
        if count > room {
            return Err(SandboxError::OutputTooLarge);
        }
        output.extend_from_slice(&chunk[..count]);
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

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
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/harn-sandbox")
            .join(format!("harn-docker-{}-{n}", std::process::id()));
        match std::fs::create_dir_all(&path) {
            Ok(()) => TempDir(path),
            Err(err) => panic!("temp dir: {err}"),
        }
    }

    fn canonical(path: &Path) -> PathBuf {
        match path.canonicalize() {
            Ok(path) => path,
            Err(err) => panic!("canonical: {err}"),
        }
    }

    fn bins() -> HostBins {
        HostBins::docker()
    }

    fn planned(cwd: &Path, command: &str) -> Plan {
        match prepare(cwd, command, &bins()) {
            Ok(Some(plan)) => plan,
            Ok(None) => panic!("sandbox route for {command}"),
            Err(err) => panic!("refused {command}: {err}"),
        }
    }

    fn refused(cwd: &Path, command: &str) {
        match prepare(cwd, command, &bins()) {
            Ok(Some(_)) => panic!("planned {command}"),
            Ok(None) => panic!("sandbox route for {command}"),
            Err(err) => assert_eq!(err.to_string(), "docker command refused"),
        }
    }

    fn stays_sandboxed(cwd: &Path, command: &str, bins: &HostBins) {
        match prepare(cwd, command, bins) {
            Ok(None) => {}
            Ok(Some(_)) => panic!("planned {command}"),
            Err(err) => panic!("refused {command}: {err}"),
        }
    }

    #[test]
    fn parse_accepts_docker_and_rejects_other_bins() {
        let parsed = match HostBins::parse(["docker"]) {
            Ok(bins) => bins,
            Err(err) => panic!("parse: {err}"),
        };
        assert!(parsed.allows("docker"));
        assert_eq!(parsed.names(), ["docker"]);
        assert!(HostBins::parse(std::iter::empty()).is_ok());
        assert_eq!(HostBins::parse(["sh"]), Err("invalid host bin"));
        assert_eq!(
            HostBins::parse(["docker", "docker"]),
            Err("invalid host bin")
        );
        assert!(!HostBins::none().allows("docker"));
    }

    #[test]
    fn query_commands_keep_only_allowlisted_flags() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        let version = planned(&cwd, "docker version");
        assert_eq!(version.args, ["version"]);
        assert!(version.container.is_none());
        let ps = planned(&cwd, "docker ps -aq --format '{{.ID}}'");
        assert_eq!(ps.args, ["ps", "--all", "--quiet", "--format", "{{.ID}}"]);
        stays_sandboxed(&cwd, "docker ps && ls", &bins());
        stays_sandboxed(&cwd, "docker ps | head", &bins());
        stays_sandboxed(&cwd, "echo $(docker version)", &bins());
        stays_sandboxed(&cwd, "docker version", &HostBins::none());
    }

    #[test]
    fn run_mounts_only_the_workspace() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        let plan = planned(&cwd, "docker run --user 1000 alpine echo hi");
        let name = plan.container.clone().unwrap_or_else(|| panic!("name"));
        assert_eq!(
            plan.args,
            vec![
                "run".to_string(),
                "--rm".to_string(),
                "--network=none".to_string(),
                "--cap-drop=ALL".to_string(),
                "--security-opt=no-new-privileges".to_string(),
                "--pids-limit=256".to_string(),
                "--memory=512m".to_string(),
                "--user".to_string(),
                host_user(),
                "--name".to_string(),
                name,
                "--workdir".to_string(),
                "/workspace".to_string(),
                "--mount".to_string(),
                format!("type=bind,src={},dst=/workspace", cwd.display()),
                "alpine".to_string(),
                "echo".to_string(),
                "hi".to_string(),
            ]
        );
        refused(&cwd, "docker run --privileged alpine");
        refused(&cwd, "docker run -v /:/host alpine");
        refused(&cwd, "docker run --mount type=bind,src=/,dst=/host alpine");
        refused(&cwd, "docker run --network=host alpine");
        refused(&cwd, "docker run --pid=host alpine");
        refused(&cwd, "docker run --cap-add SYS_ADMIN alpine");
        refused(&cwd, "docker run -d alpine");
        refused(&cwd, "docker exec alpine sh");
        refused(&cwd, "docker compose up");
        refused(&cwd, "docker --host unix:///var/run/docker.sock ps");
        refused(&cwd, "docker system prune");
        refused(&cwd, "docker run alpine rm -rf /");
        refused(&cwd, "docker run --entrypoint rm alpine -rf /");
        let _ = planned(&cwd, "docker run alpine rm -rf subdir");
    }

    #[test]
    fn build_uses_the_workspace_and_rejects_outside_dockerfiles() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        let dockerfile = cwd.join("Dockerfile");
        if let Err(error) = std::fs::write(&dockerfile, "FROM alpine\n") {
            panic!("dockerfile: {error}");
        }
        let plan = planned(&cwd, "docker build -t app:latest -f Dockerfile .");
        assert_eq!(
            plan.args,
            vec![
                "build".to_string(),
                "--network=none".to_string(),
                "--tag".to_string(),
                "app:latest".to_string(),
                "--file".to_string(),
                dockerfile.display().to_string(),
                cwd.display().to_string(),
            ]
        );
        refused(&cwd, "docker build -f /etc/passwd .");
        refused(&cwd, "docker build -f ../Dockerfile .");
        refused(&cwd, "docker build https://example.com/image.git");
        refused(&cwd, "docker build --secret id=ssh,src=/tmp/key .");
        refused(&cwd, "docker build --network=host .");
        if let Err(error) = std::os::unix::fs::symlink("/etc/passwd", cwd.join("linked")) {
            panic!("symlink: {error}");
        }
        refused(&cwd, "docker build -f linked .");
    }

    #[test]
    fn a_comma_in_the_workspace_cannot_change_the_mount() {
        let parent = temp_dir();
        let cwd = parent.0.join("a,b");
        if let Err(error) = std::fs::create_dir(&cwd) {
            panic!("dir: {error}");
        }
        let cwd = canonical(&cwd);
        match prepare(&cwd, "docker run alpine", &bins()) {
            Ok(_) => panic!("comma workspace was mounted"),
            Err(err) => assert_eq!(err.to_string(), "invalid path"),
        }
    }

    fn write_script(path: &Path, body: &str) {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o755);
        let mut file = match options.open(path) {
            Ok(file) => file,
            Err(err) => panic!("script: {err}"),
        };
        use std::io::Write;
        if let Err(error) = file.write_all(body.as_bytes()) {
            panic!("write script: {error}");
        }
        if let Err(error) = file.sync_all() {
            panic!("sync script: {error}");
        }
    }

    #[tokio::test]
    async fn execute_uses_a_clean_environment() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        let program = dir.0.join("docker");
        write_script(
            &program,
            "#!/bin/sh\nprintf '%s\\n' \"$@\"\nprintf 'config=%s\\n' \"$DOCKER_CONFIG\"\nprintf 'mode=%s\\n' \"$(stat -c %a \"$DOCKER_CONFIG\")\"\nif [ -n \"${HOME+x}\" ]; then printf 'home-set\\n'; fi\n",
        );
        let plan = planned(&cwd, "docker version");
        let output = match execute(
            &cwd,
            &plan,
            &program,
            Limits {
                timeout: Duration::from_secs(5),
                max_output: 4096,
            },
        )
        .await
        {
            Ok(output) => output,
            Err(err) => panic!("execute: {err}"),
        };
        assert_eq!(output.exit_code, 0);
        assert!(output.stdout.starts_with("version\n"), "{}", output.stdout);
        assert!(output.stdout.contains("config=/"), "{}", output.stdout);
        assert!(output.stdout.contains("mode=700\n"), "{}", output.stdout);
        assert!(!output.stdout.contains("home-set"));
    }

    #[tokio::test]
    async fn execute_stops_when_output_exceeds_the_cap() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        let program = dir.0.join("docker");
        write_script(&program, "#!/bin/sh\nprintf '0123456789'\n");
        let plan = planned(&cwd, "docker version");
        let err = match execute(
            &cwd,
            &plan,
            &program,
            Limits {
                timeout: Duration::from_secs(5),
                max_output: 4,
            },
        )
        .await
        {
            Ok(_) => panic!("output was not capped"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "output too large");
    }

    #[tokio::test]
    async fn execute_times_out_and_cleans_up_a_run_container() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        let program = dir.0.join("docker");
        let marker = dir.0.join("cleaned");
        write_script(
            &program,
            &format!(
                "#!/bin/sh\ncase \"$1\" in\n  kill|rm) printf cleaned >> '{}'; exit 0 ;;\nesac\nexec sleep 30\n",
                marker.display()
            ),
        );
        let plan = planned(&cwd, "docker run alpine sleep 30");
        let err = match execute(
            &cwd,
            &plan,
            &program,
            Limits {
                timeout: Duration::from_millis(200),
                max_output: 4096,
            },
        )
        .await
        {
            Ok(_) => panic!("run did not time out"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "timed out");
        let mut text = String::new();
        for _ in 0..50 {
            text = match std::fs::read_to_string(&marker) {
                Ok(text) => text,
                Err(_) => String::new(),
            };
            if text.matches("cleaned").count() >= 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            text.matches("cleaned").count() >= 2,
            "cleanup marker: {text}"
        );
    }
}
