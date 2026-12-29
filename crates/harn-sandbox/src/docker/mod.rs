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

mod constants;
mod name;
mod types;

use constants::{BUILD, IMAGES, PS, RUN};
use name::{
    base_name, capture, container_name, cwd_arg, host_user, mount_source, parse_opts, path_text,
    valid_assignment, valid_command_arg, valid_env, valid_image, valid_platform, valid_target,
    valid_user,
};
use types::{ConfigDir, ContainerCleanup};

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

#[cfg(test)]
mod tests;
