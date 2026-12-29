//! Refuse a shell command that wipes `/` or leaves the workspace.
//!
//! The check runs before the process starts. A hit does not spawn.

use super::SandboxError;
use std::path::{Component, Path, PathBuf};

mod invocation_substitution;
mod wipe;

use invocation_substitution::{
    Invocation, Place, base_name, invocation, leaves_workspace, nested_shell, refused,
};
use wipe::{classify, dd_wipes, locate, operands, parse, wipes};

const MAX_DEPTH: usize = 8;

/// Return an error when `command` would wipe `/`, the workspace, or a path
/// outside `cwd`. `cwd` is the workspace root.
pub fn check_command(cwd: &Path, command: &str) -> Result<(), SandboxError> {
    check_script(cwd, command, 0)
}

/// True when a parsed command runs `git push`.
///
/// The check uses the same word split as [`check_command`]. A quoted word stays
/// one argument. An option value such as `-C ../repo` is not the subcommand.
pub fn command_pushes(command: &str) -> bool {
    push_script(command, 0)
}

fn push_script(command: &str, depth: usize) -> bool {
    if depth > MAX_DEPTH || opaque_shell(command) {
        return false;
    }
    let parsed = parse(command);
    for words in &parsed.commands {
        let Some(inv) = invocation(words) else {
            continue;
        };
        if git_subcommand(&inv.args) == Some("push") && base_name(&inv.program) == "git" {
            return true;
        }
    }
    parsed
        .nested
        .iter()
        .any(|nested| push_script(nested, depth + 1))
}

fn git_subcommand(args: &[String]) -> Option<&str> {
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if matches!(
            arg.as_str(),
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace"
        ) {
            index += 2;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return Some(arg.as_str());
    }
    None
}

/// Whether a host-shell command needs a destructive approval ask.
///
/// The check is best effort. When the parser cannot see the effect, it asks.
pub fn needs_destructive_ask(cwd: &Path, command: &str) -> bool {
    ask_script(cwd, command, 0)
}

/// Whether `words` is one destructive command. `words` are already split.
pub(crate) fn command_wipes(cwd: &Path, words: &[String]) -> bool {
    check_one(cwd, words, 0).is_err()
}

/// Words of `input` when it is one command and contains no substitution.
pub(crate) fn single_command(input: &str) -> Option<Vec<String>> {
    let parsed = parse(input);
    if !parsed.nested.is_empty() || parsed.commands.len() != 1 {
        return None;
    }
    parsed.commands.into_iter().next()
}

/// A file under canonical `cwd`. A symlink that leaves `cwd` is rejected.
pub(crate) fn workspace_file(cwd: &Path, raw: &str) -> Option<PathBuf> {
    if raw.is_empty()
        || raw.starts_with('-')
        || raw
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '*' | '?' | '['))
    {
        return None;
    }
    if !matches!(classify(cwd, raw), Place::Inside) {
        return None;
    }
    let located = locate(cwd, raw);
    if located == cwd || !located.starts_with(cwd) {
        return None;
    }
    match std::fs::canonicalize(&located) {
        Ok(canon) if canon.starts_with(cwd) && canon != cwd && canon.is_file() => Some(canon),
        Ok(_) => None,
        Err(_) => None,
    }
}

fn opaque_shell(command: &str) -> bool {
    let mut chars = command.chars().peekable();
    let mut quote = None;
    while let Some(ch) = chars.next() {
        if let Some(open) = quote {
            if ch == '\\' && open == '"' {
                let _ = chars.next();
                continue;
            }
            if ch == open {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '$' | '`' | '(' | ')' | '{' | '}' => return true,
            _ => {}
        }
    }
    false
}

fn check_script(cwd: &Path, command: &str, depth: usize) -> Result<(), SandboxError> {
    if depth > MAX_DEPTH {
        return refused();
    }
    if opaque_shell(command) {
        return Err(SandboxError::OpaqueCommand);
    }
    let parsed = parse(command);
    for words in &parsed.commands {
        check_one(cwd, words, depth)?;
    }
    for nested in &parsed.nested {
        check_script(cwd, nested, depth + 1)?;
    }
    Ok(())
}

fn ask_script(cwd: &Path, command: &str, depth: usize) -> bool {
    if depth > MAX_DEPTH || opaque_shell(command) {
        return true;
    }
    let parsed = parse(command);
    for words in &parsed.commands {
        if ask_one(cwd, words, depth) {
            return true;
        }
    }
    for nested in &parsed.nested {
        if ask_script(cwd, nested, depth + 1) {
            return true;
        }
    }
    false
}

fn ask_one(cwd: &Path, words: &[String], depth: usize) -> bool {
    if words.is_empty() {
        return false;
    }
    if ask_redirects(cwd, words) {
        return true;
    }
    let Some(inv) = invocation(words) else {
        return true;
    };
    if ask_program(cwd, &inv) {
        return true;
    }
    ask_nested_shell(cwd, &inv, depth)
}

fn ask_redirects(cwd: &Path, words: &[String]) -> bool {
    let mut index = 0;
    while index < words.len() {
        let word = &words[index];
        if word == ">" || word == ">>" {
            let Some(target) = words.get(index + 1) else {
                return true;
            };
            if !matches!(classify(cwd, target), Place::Inside) {
                return true;
            }
            index += 2;
            continue;
        }
        if word.contains('>') {
            return true;
        }
        index += 1;
    }
    false
}

fn ask_program(cwd: &Path, inv: &Invocation) -> bool {
    match inv.program.as_str() {
        "rm" | "unlink" | "rmdir" | "shred" => true,
        "mkfs" => true,
        name if name.starts_with("mkfs.") => true,
        "sudo" | "su" | "doas" | "pkexec" => true,
        "reboot" | "shutdown" | "poweroff" | "halt" => true,
        "eval" => true,
        "find" => find_asks(inv),
        "git" => git_asks(inv),
        "docker" | "podman" => container_asks(inv),
        "tee" | "cp" | "mv" | "install" | "ln" | "dd" | "chmod" | "chown" => {
            write_target_outside(cwd, inv)
        }
        "python" | "python2" | "python3" | "node" | "nodejs" | "perl" | "ruby" | "php" => inv
            .args
            .iter()
            .any(|arg| matches!(arg.as_str(), "-c" | "-e")),
        _ => false,
    }
}

fn find_asks(inv: &Invocation) -> bool {
    inv.args.iter().any(|arg| arg == "-delete")
        || inv.args.windows(2).any(|pair| {
            matches!(pair[0].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
                && base_name(&pair[1]) == "rm"
        })
}

fn git_asks(inv: &Invocation) -> bool {
    if inv.args.iter().any(|arg| {
        arg == "-C" || arg.starts_with("-C") || arg == "-c" || arg.starts_with("--git-dir")
    }) {
        return true;
    }
    let Some(subcommand) = inv.args.iter().find(|arg| !arg.starts_with('-')) else {
        return false;
    };
    match subcommand.as_str() {
        "clean" => true,
        "reset" => inv.args.iter().any(|arg| arg == "--hard"),
        _ => false,
    }
}

fn container_asks(inv: &Invocation) -> bool {
    let mut args = inv.args.as_slice();
    while let Some(first) = args.first() {
        if first.starts_with('-') {
            args = &args[1..];
            continue;
        }
        break;
    }
    let Some(first) = args.first() else {
        return true;
    };
    if first == "compose" {
        let sub = args
            .iter()
            .skip(1)
            .find(|arg| !arg.starts_with('-'))
            .map(String::as_str);
        return !matches!(sub, Some("ps" | "logs" | "version" | "config" | "images"));
    }
    !matches!(
        first.as_str(),
        "version"
            | "info"
            | "ps"
            | "images"
            | "inspect"
            | "logs"
            | "top"
            | "stats"
            | "port"
            | "context"
    )
}

fn write_target_outside(cwd: &Path, inv: &Invocation) -> bool {
    match inv.program.as_str() {
        "tee" => operands(&inv.args)
            .iter()
            .any(|op| !matches!(classify(cwd, op), Place::Inside)),
        "dd" => dd_wipes(cwd, inv),
        "chmod" | "chown" => operands(&inv.args)
            .iter()
            .skip(1)
            .any(|op| !matches!(classify(cwd, op), Place::Inside | Place::Here)),
        "cp" | "mv" | "install" | "ln" => {
            let ops = operands(&inv.args);
            match ops.last() {
                Some(target) => !matches!(classify(cwd, target), Place::Inside | Place::Here),
                None => true,
            }
        }
        _ => true,
    }
}

fn ask_nested_shell(cwd: &Path, inv: &Invocation, depth: usize) -> bool {
    match inv.program.as_str() {
        "eval" => true,
        "sh" | "bash" | "dash" | "zsh" | "ksh" | "ash" => {
            let Some(flag) = inv.args.iter().position(|arg| arg == "-c") else {
                return false;
            };
            let Some(script) = inv.args.get(flag + 1) else {
                return true;
            };
            if script.contains('$') || script.contains('`') {
                return true;
            }
            ask_script(cwd, script, depth + 1)
        }
        _ => false,
    }
}

fn check_one(cwd: &Path, words: &[String], depth: usize) -> Result<(), SandboxError> {
    if words.iter().any(|word| word == "--no-preserve-root") {
        return refused();
    }
    let Some(inv) = invocation(words) else {
        if words.iter().any(|word| {
            matches!(
                base_name(word),
                "timeout" | "xargs" | "setsid" | "ionice" | "taskset" | "stdbuf" | "nice" | "time"
            )
        }) {
            return refused();
        }
        return Ok(());
    };
    if leaves_workspace(cwd, &inv) || wipes(cwd, &inv) {
        return refused();
    }
    nested_shell(cwd, &inv, depth)
}

struct Parser<'a> {
    chars: &'a [char],
    index: usize,
    commands: Vec<Vec<String>>,
    nested: Vec<String>,
    words: Vec<String>,
    word: String,
}

#[cfg(test)]
mod tests;
