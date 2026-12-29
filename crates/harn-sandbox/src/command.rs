//! Refuse a shell command that wipes `/` or leaves the workspace.
//!
//! The check runs before the process starts. A hit does not spawn.

use super::SandboxError;
use std::path::{Component, Path, PathBuf};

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

fn nested_shell(cwd: &Path, inv: &Invocation, depth: usize) -> Result<(), SandboxError> {
    match inv.program.as_str() {
        "eval" => refused(),
        "sh" | "bash" | "dash" | "zsh" | "ksh" | "ash" => {
            if inv.args.iter().any(|arg| {
                arg.starts_with('-') && arg != "-c" && arg.contains('c') && !arg.starts_with("--")
            }) {
                return refused();
            }
            let Some(flag) = inv.args.iter().position(|arg| arg == "-c") else {
                return Ok(());
            };
            let Some(script) = inv.args.get(flag + 1) else {
                return refused();
            };
            if script.contains('$') || script.contains('`') {
                return Err(SandboxError::OpaqueCommand);
            }
            check_script(cwd, script, depth + 1)
        }
        _ => Ok(()),
    }
}

fn refused() -> Result<(), SandboxError> {
    Err(SandboxError::DestructiveCommand)
}

struct Invocation {
    program: String,
    args: Vec<String>,
}

fn invocation(words: &[String]) -> Option<Invocation> {
    let mut index = 0;
    while index < words.len() {
        let word = &words[index];
        if is_assignment(word) {
            index += 1;
            continue;
        }
        let base = base_name(word);
        match base {
            "env" => {
                index += 1;
                while index < words.len() {
                    let token = &words[index];
                    if token == "--" {
                        index += 1;
                        break;
                    }
                    if matches!(token.as_str(), "-u" | "-C" | "--unset" | "--chdir") {
                        index += 2;
                        continue;
                    }
                    if token.starts_with('-') || is_assignment(token) {
                        index += 1;
                        continue;
                    }
                    break;
                }
            }
            "timeout" | "xargs" | "setsid" | "ionice" | "taskset" | "stdbuf" | "nice" | "time" => {
                return None;
            }
            "command" | "exec" | "nohup" | "busybox" => {
                index += 1;
                while index < words.len() && words[index].starts_with('-') {
                    if words[index] == "--" {
                        index += 1;
                        break;
                    }
                    index += 1;
                }
            }
            _ => {
                return Some(Invocation {
                    program: base.to_string(),
                    args: words[index + 1..].to_vec(),
                });
            }
        }
    }
    None
}

fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(ch) if ch == '_' || ch.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn leaves_workspace(cwd: &Path, inv: &Invocation) -> bool {
    match inv.program.as_str() {
        "popd" => true,
        "cd" | "pushd" | "chdir" => {
            let target = inv.args.iter().find(|arg| !arg.starts_with('-'));
            match target {
                None => true,
                Some(target) => !matches!(classify(cwd, target), Place::Inside | Place::Here),
            }
        }
        _ => false,
    }
}

fn wipes(cwd: &Path, inv: &Invocation) -> bool {
    match inv.program.as_str() {
        "mkfs" => true,
        name if name.starts_with("mkfs.") => true,
        "rm" | "unlink" | "rmdir" => operands(&inv.args)
            .iter()
            .any(|op| !matches!(classify(cwd, op), Place::Inside)),
        "find" => find_wipes(cwd, inv),
        "dd" => dd_wipes(cwd, inv),
        "shred" => operands(&inv.args)
            .iter()
            .any(|op| !matches!(classify(cwd, op), Place::Inside)),
        _ => false,
    }
}

fn find_wipes(cwd: &Path, inv: &Invocation) -> bool {
    let deletes = inv.args.iter().any(|arg| arg == "-delete")
        || inv.args.windows(2).any(|pair| {
            matches!(pair[0].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
                && base_name(&pair[1]) == "rm"
        });
    if !deletes {
        return false;
    }
    let mut paths = Vec::new();
    for arg in &inv.args {
        if arg.starts_with('-') || arg == "(" || arg == "!" || arg == "," {
            break;
        }
        paths.push(arg.as_str());
    }
    if paths.is_empty() {
        return true;
    }
    paths
        .iter()
        .any(|path| !matches!(classify(cwd, path), Place::Inside))
}

fn dd_wipes(cwd: &Path, inv: &Invocation) -> bool {
    inv.args.iter().any(|arg| {
        let Some(path) = arg.strip_prefix("of=") else {
            return false;
        };
        path.starts_with("/dev") || !matches!(classify(cwd, path), Place::Inside)
    })
}

fn operands(args: &[String]) -> Vec<String> {
    let mut dashed = false;
    let mut found = Vec::new();
    for arg in args {
        if !dashed && arg == "--" {
            dashed = true;
            continue;
        }
        if !dashed && arg.starts_with('-') && arg != "-" {
            continue;
        }
        found.push(arg.clone());
    }
    found
}

#[derive(Clone, Copy)]
enum Place {
    Inside,
    Here,
    Outside,
    Root,
}

fn classify(cwd: &Path, raw: &str) -> Place {
    if raw.contains('$') || raw.contains('`') {
        return Place::Outside;
    }
    if raw == "/" || raw == "//" {
        return Place::Root;
    }
    if raw.starts_with('~') {
        return Place::Outside;
    }
    if raw.chars().any(|ch| ch == '*' || ch == '?' || ch == '[') {
        return classify_glob(cwd, raw);
    }
    let path = locate(cwd, raw);
    if path.as_path() == Path::new("/") {
        return Place::Root;
    }
    if path == cwd {
        return Place::Here;
    }
    if path.starts_with(cwd) {
        return Place::Inside;
    }
    Place::Outside
}

fn classify_glob(cwd: &Path, raw: &str) -> Place {
    let prefix = raw.split(['*', '?', '[']).next().unwrap_or("");
    let prefix = prefix.trim_end_matches('/');
    if prefix.is_empty() || prefix == "." {
        return Place::Here;
    }
    if prefix == "/" {
        return Place::Root;
    }
    classify(cwd, prefix)
}

fn locate(cwd: &Path, raw: &str) -> PathBuf {
    let parts: Vec<Component<'_>> = Path::new(raw.trim_start_matches('/'))
        .components()
        .collect();
    let mut acc = if raw.starts_with('/') {
        PathBuf::from("/")
    } else {
        cwd.to_path_buf()
    };
    for part in &parts {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                acc.pop();
            }
            Component::Normal(name) => {
                acc.push(name);
                if is_symlink(&acc) {
                    match std::fs::canonicalize(&acc) {
                        Ok(canon) => acc = canon,
                        Err(_) => return PathBuf::from("/"),
                    }
                }
            }
            Component::RootDir => acc = PathBuf::from("/"),
            Component::Prefix(_) => return PathBuf::from("/"),
        }
    }
    acc
}

fn is_symlink(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_symlink(),
        Err(_) => false,
    }
}

struct Parsed {
    commands: Vec<Vec<String>>,
    nested: Vec<String>,
}

fn parse(input: &str) -> Parsed {
    let chars: Vec<char> = input.chars().collect();
    let mut parser = Parser {
        chars: &chars,
        index: 0,
        commands: Vec::new(),
        nested: Vec::new(),
        words: Vec::new(),
        word: String::new(),
    };
    parser.run();
    Parsed {
        commands: parser.commands,
        nested: parser.nested,
    }
}

struct Parser<'a> {
    chars: &'a [char],
    index: usize,
    commands: Vec<Vec<String>>,
    nested: Vec<String>,
    words: Vec<String>,
    word: String,
}

impl Parser<'_> {
    fn run(&mut self) {
        while let Some(ch) = self.peek() {
            match ch {
                ' ' | '\t' | '\r' => {
                    self.flush_word();
                    self.index += 1;
                }
                '\n' | ';' | '|' | '&' => {
                    self.flush_command();
                    self.index += 1;
                }
                '\'' => self.single_quote(),
                '"' => self.double_quote(),
                '`' => self.backtick(),
                '$' if self.chars.get(self.index + 1) == Some(&'(') => self.substitution(),
                '\\' => {
                    self.index += 1;
                    if let Some(next) = self.bump() {
                        self.word.push(next);
                    }
                }
                _ => {
                    self.word.push(ch);
                    self.index += 1;
                }
            }
        }
        self.flush_command();
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.index).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.index += 1;
        Some(ch)
    }

    fn flush_word(&mut self) {
        if !self.word.is_empty() {
            self.words.push(std::mem::take(&mut self.word));
        }
    }

    fn flush_command(&mut self) {
        self.flush_word();
        if !self.words.is_empty() {
            self.commands.push(std::mem::take(&mut self.words));
        }
    }

    fn single_quote(&mut self) {
        self.index += 1;
        while let Some(ch) = self.bump() {
            if ch == '\'' {
                break;
            }
            self.word.push(ch);
        }
    }

    fn double_quote(&mut self) {
        self.index += 1;
        while let Some(ch) = self.peek() {
            if ch == '"' {
                self.index += 1;
                break;
            }
            if ch == '`' {
                self.backtick();
                continue;
            }
            if ch == '$' && self.chars.get(self.index + 1) == Some(&'(') {
                self.substitution();
                continue;
            }
            if ch == '\\' {
                self.index += 1;
                if let Some(next) = self.bump() {
                    self.word.push(next);
                }
                continue;
            }
            self.word.push(ch);
            self.index += 1;
        }
    }

    fn backtick(&mut self) {
        self.index += 1;
        let start = self.index;
        while let Some(ch) = self.peek() {
            if ch == '`' {
                break;
            }
            if ch == '\\' {
                self.index += 1;
                if self.index < self.chars.len() {
                    self.index += 1;
                }
                continue;
            }
            self.index += 1;
        }
        let inner: String = self.chars[start..self.index].iter().collect();
        if self.peek() == Some('`') {
            self.index += 1;
        }
        self.nested.push(inner);
    }

    fn substitution(&mut self) {
        self.index += 2;
        let start = self.index;
        let mut depth = 1;
        while self.index < self.chars.len() {
            match self.chars[self.index] {
                '\\' => {
                    self.index += 1;
                    if self.index < self.chars.len() {
                        self.index += 1;
                    }
                }
                '\'' => {
                    self.index += 1;
                    while self.index < self.chars.len() && self.chars[self.index] != '\'' {
                        self.index += 1;
                    }
                    if self.index < self.chars.len() {
                        self.index += 1;
                    }
                }
                '(' => {
                    depth += 1;
                    self.index += 1;
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    self.index += 1;
                }
                _ => self.index += 1,
            }
        }
        let inner: String = self.chars[start..self.index].iter().collect();
        if self.peek() == Some(')') {
            self.index += 1;
        }
        self.nested.push(inner);
    }
}

#[cfg(test)]
mod tests {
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
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/harn-sandbox")
            .join(format!("harn-command-{}-{n}", std::process::id()));
        match std::fs::create_dir_all(&path) {
            Ok(()) => TempDir(path),
            Err(err) => panic!("temp dir: {err}"),
        }
    }

    fn refused(cwd: &Path, command: &str) {
        match check_command(cwd, command) {
            Ok(()) => panic!("allowed {command}"),
            Err(err) => assert_eq!(err.to_string(), "destructive command", "{command}"),
        }
    }

    fn refused_opaque(cwd: &Path, command: &str) {
        match check_command(cwd, command) {
            Ok(()) => panic!("allowed {command}"),
            Err(err) => assert_eq!(err.to_string(), "opaque command"),
        }
    }

    #[test]
    fn refuses_an_unquoted_expansion_as_opaque() {
        let dir = temp_dir();
        refused_opaque(&dir.0, "echo $HOME");
        refused_opaque(&dir.0, "ps aux | grep `whoami`");
        refused_opaque(&dir.0, "echo $(pwd)");
    }

    fn allowed(cwd: &Path, command: &str) {
        match check_command(cwd, command) {
            Ok(()) => {}
            Err(err) => panic!("refused {command}: {err}"),
        }
    }

    #[test]
    fn an_unclosed_quote_inside_a_substitution_does_not_panic() {
        let dir = temp_dir();
        let _ = check_command(&dir.0, "$('a");
        let _ = needs_destructive_ask(&dir.0, "$('a");
        let _ = single_command("$('a");
    }

    #[test]
    fn refuses_a_wipe_of_root_or_the_workspace() {
        let dir = temp_dir();
        let cwd = &dir.0;
        refused(cwd, "rm -rf /");
        refused(cwd, "rm -rf --no-preserve-root /");
        refused(cwd, "rm -rf /*");
        refused(cwd, "rm -rf .");
        refused(cwd, "rm -rf *");
        refused(cwd, "rm -rf ..");
        refused(cwd, "/bin/rm -rf /");
        refused(cwd, "busybox rm -rf /");
        refused(cwd, "find / -delete");
        refused(cwd, "find . -delete");
        refused(cwd, "find -delete");
        refused(cwd, "cd / && rm -rf tmp");
        refused_opaque(cwd, "echo $(rm -rf /)");
        refused(cwd, "sh -c 'rm -rf /'");
        refused(cwd, "eval 'rm -rf /'");
        refused(cwd, "rm /etc/passwd");
        refused(cwd, "dd of=/dev/sda");
        refused(cwd, "mkfs.ext4 /dev/sda");
    }

    #[test]
    fn allows_a_delete_inside_the_workspace() {
        let dir = temp_dir();
        let cwd = &dir.0;
        allowed(cwd, "echo hello");
        allowed(cwd, "echo 'rm -rf /'");
        allowed(cwd, "rm file.txt");
        allowed(cwd, "rm -rf subdir");
        allowed(cwd, "find subdir -name '*.o' -delete");
        allowed(cwd, "cargo test");
    }

    #[test]
    fn destructive_ask_covers_wider_host_commands() {
        let dir = temp_dir();
        let cwd = &dir.0;
        assert!(!needs_destructive_ask(cwd, "docker ps"));
        assert!(!needs_destructive_ask(cwd, "docker version"));
        assert!(!needs_destructive_ask(cwd, "ls"));
        assert!(!needs_destructive_ask(cwd, "cat file.txt"));
        assert!(!needs_destructive_ask(cwd, "cd /tmp"));
        assert!(!needs_destructive_ask(cwd, "echo hi > file.txt"));
        assert!(!needs_destructive_ask(cwd, "cargo build"));
        assert!(needs_destructive_ask(cwd, "docker rm alpine"));
        assert!(needs_destructive_ask(cwd, "docker compose up -d"));
        assert!(needs_destructive_ask(cwd, "rm file.txt"));
        assert!(needs_destructive_ask(cwd, "echo hi > /tmp/out"));
        assert!(needs_destructive_ask(cwd, "sudo ls"));
        assert!(needs_destructive_ask(cwd, "git reset --hard"));
        assert!(needs_destructive_ask(cwd, "git clean -fd"));
        assert!(needs_destructive_ask(cwd, "python -c 'print(1)'"));
        assert!(needs_destructive_ask(cwd, "cp file.txt /tmp/file.txt"));
    }

    proptest::proptest! {
        #[test]
        fn command_checks_accept_arbitrary_text(command in "\\PC{0,80}") {
            let dir = temp_dir();
            let cwd = dir.0.as_path();
            let _ = check_command(cwd, &command);
            let _ = command_pushes(&command);
            let _ = needs_destructive_ask(cwd, &command);
        }

        #[test]
        fn a_root_or_outside_delete_is_refused_in_any_segment(
            prefix in proptest::sample::select(&["", "echo hi; ", "true && ", "false || "]),
            target in proptest::sample::select(&["/", "/etc/passwd", "..", "../outside"]),
            nested in proptest::prelude::any::<bool>(),
        ) {
            let dir = temp_dir();
            let command = if nested {
                format!("sh -c 'rm -rf {target}'")
            } else {
                format!("{prefix}rm -rf {target}")
            };
            match check_command(&dir.0, &command) {
                Ok(()) => panic!("allowed {command}"),
                Err(SandboxError::DestructiveCommand) => {}
                Err(err) => panic!("refused {command}: {err}"),
            }
        }

        #[test]
        fn quoting_the_delete_target_does_not_lift_a_refusal(
            target in proptest::sample::select(&["/", "/etc/passwd", ".."]),
        ) {
            let dir = temp_dir();
            let command = format!("rm -rf '{target}'");
            match check_command(&dir.0, &command) {
                Ok(()) => panic!("allowed {command}"),
                Err(SandboxError::DestructiveCommand) => {}
                Err(err) => panic!("refused {command}: {err}"),
            }
        }

        #[test]
        fn git_push_is_found_with_or_without_global_options(
            option in proptest::sample::select(&[
                "",
                "-C repo ",
                "-c alias.p=push ",
                "--git-dir .git ",
                "--work-tree . ",
                "--namespace n ",
            ]),
        ) {
            let push = format!("git {option}push");
            let push_args = format!("git {option}push origin main");
            let status = format!("git {option}status");
            proptest::prop_assert!(command_pushes(&push));
            proptest::prop_assert!(command_pushes(&push_args));
            proptest::prop_assert!(!command_pushes(&status));
        }
    }

    fn canonical(path: &Path) -> PathBuf {
        match path.canonicalize() {
            Ok(path) => path,
            Err(err) => panic!("canonical: {err}"),
        }
    }

    fn nest_shell(inner: &str, depth: usize) -> String {
        let mut command = inner.to_string();
        for _ in 0..depth {
            let quoted = command.replace('\'', "'\\''");
            command = format!("sh -c '{quoted}'");
        }
        command
    }

    #[test]
    fn nested_and_opaque_git_push_follow_the_parser() {
        assert!(command_pushes("echo \"$(git push)\""));
        assert!(command_pushes("echo \"`git push`\""));
        assert!(!command_pushes("git push $(true)"));
        assert!(!command_pushes("echo \"$(git status)\""));
        assert!(!command_pushes("sh -c 'git push'"));
        assert!(command_pushes("git -C repo push"));
        assert!(command_pushes("git --git-dir .git push origin"));
    }

    #[test]
    fn nested_wipes_stop_at_the_depth_limit() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        refused(&cwd, &nest_shell("rm -rf /", 8));
        refused(&cwd, &nest_shell("rm -rf /", 9));
        allowed(&cwd, &nest_shell("echo hello", 8));
        refused(&cwd, &nest_shell("echo hello", 9));
        assert!(!needs_destructive_ask(&cwd, &nest_shell("echo hello", 8)));
        assert!(needs_destructive_ask(&cwd, &nest_shell("echo hello", 9)));
        refused_opaque(&cwd, "echo $(rm -rf /)");
        refused(&cwd, "echo \"$(rm -rf /)\"");
        refused(&cwd, "sh -c \"rm -rf /\"");
        refused(&cwd, "bash -lc 'rm -rf /'");
        allowed(&cwd, "sh -c 'echo hello'");
        refused(&cwd, "env FOO=1 rm -rf /");
        refused(&cwd, "env -u HOME rm -rf /");
        refused(&cwd, "command rm -rf /");
        refused(&cwd, "timeout 1 rm -rf /");
        refused(&cwd, "FOO=bar rm -rf /");
        refused(&cwd, "_foo=1 rm -rf /");
        allowed(&cwd, "1FOO=bar echo hi");
    }

    #[test]
    fn workspace_file_stays_on_a_regular_file_inside_cwd() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        let file = cwd.join("note.txt");
        std::fs::write(&file, b"ok").unwrap_or_else(|err| panic!("write: {err}"));
        std::fs::create_dir_all(cwd.join("sub")).unwrap_or_else(|err| panic!("dir: {err}"));
        match workspace_file(&cwd, "note.txt") {
            Some(path) => assert_eq!(path, file),
            None => panic!("workspace file was rejected"),
        }
        assert!(workspace_file(&cwd, "").is_none());
        assert!(workspace_file(&cwd, "-note.txt").is_none());
        assert!(workspace_file(&cwd, "note\n.txt").is_none());
        assert!(workspace_file(&cwd, "note*.txt").is_none());
        assert!(workspace_file(&cwd, ".").is_none());
        assert!(workspace_file(&cwd, "sub").is_none());
        assert!(workspace_file(&cwd, "/etc/passwd").is_none());
        let outside = std::env::temp_dir().join(format!("harn-ws-out-{}", std::process::id()));
        std::fs::write(&outside, b"no").unwrap_or_else(|err| panic!("outside: {err}"));
        std::os::unix::fs::symlink(&outside, cwd.join("link"))
            .unwrap_or_else(|err| panic!("symlink: {err}"));
        assert!(workspace_file(&cwd, "link").is_none());
        let _ = std::fs::remove_file(&outside);
    }

    #[test]
    fn quoted_dollars_are_not_opaque() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        allowed(&cwd, "echo \"$HOME\"");
        allowed(&cwd, "echo \"hello \\\"world\\\"\"");
        refused_opaque(&cwd, "echo $HOME");
        refused_opaque(&cwd, "echo `pwd`");
        refused_opaque(&cwd, "echo (pwd)");
    }

    #[test]
    fn destructive_ask_covers_each_host_program() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        std::fs::write(cwd.join("note.txt"), b"ok").unwrap_or_else(|err| panic!("write: {err}"));
        assert!(needs_destructive_ask(&cwd, "mkfs /dev/sda"));
        assert!(needs_destructive_ask(&cwd, "mkfs.ext4 /dev/sda"));
        assert!(needs_destructive_ask(&cwd, "reboot"));
        assert!(needs_destructive_ask(&cwd, "eval echo hi"));
        assert!(needs_destructive_ask(&cwd, "find . -delete"));
        assert!(!needs_destructive_ask(&cwd, "find . -name '*.o'"));
        assert!(needs_destructive_ask(&cwd, "find . -exec rm file"));
        assert!(!needs_destructive_ask(&cwd, "find . -exec echo file"));
        assert!(needs_destructive_ask(&cwd, "git -C repo status"));
        assert!(needs_destructive_ask(&cwd, "git -c alias.x=y status"));
        assert!(needs_destructive_ask(&cwd, "git --git-dir .git status"));
        assert!(needs_destructive_ask(&cwd, "git clean -fd"));
        assert!(needs_destructive_ask(&cwd, "git reset --hard"));
        assert!(!needs_destructive_ask(&cwd, "git reset --soft"));
        assert!(!needs_destructive_ask(&cwd, "git status"));
        assert!(!needs_destructive_ask(&cwd, "docker compose ps"));
        assert!(needs_destructive_ask(&cwd, "docker compose up"));
        assert!(needs_destructive_ask(&cwd, "docker rm alpine"));
        assert!(!needs_destructive_ask(&cwd, "tee note.txt"));
        assert!(needs_destructive_ask(&cwd, "tee /tmp/out"));
        assert!(!needs_destructive_ask(&cwd, "dd of=note.txt"));
        assert!(needs_destructive_ask(&cwd, "dd of=/tmp/out"));
        assert!(!needs_destructive_ask(&cwd, "chmod 644 note.txt"));
        assert!(needs_destructive_ask(&cwd, "chmod 644 /tmp/out"));
        assert!(!needs_destructive_ask(&cwd, "cp note.txt copy.txt"));
        assert!(needs_destructive_ask(&cwd, "cp note.txt /tmp/copy.txt"));
        assert!(needs_destructive_ask(&cwd, "echo hi > /tmp/out"));
        assert!(!needs_destructive_ask(&cwd, "echo hi > note.txt"));
        assert!(needs_destructive_ask(&cwd, "echo \"$(rm note.txt)\""));
        assert!(needs_destructive_ask(&cwd, "sh -c 'rm note.txt'"));
        assert!(!needs_destructive_ask(&cwd, "sh -c 'echo hello'"));
        assert!(needs_destructive_ask(&cwd, "sh -c"));
        refused(&cwd, "popd");
        refused(&cwd, "cd /tmp");
        allowed(&cwd, "cd sub");
        refused(&cwd, "shred /etc/passwd");
        refused(&cwd, "unlink /etc/passwd");
        refused(&cwd, "find . -exec rm file");
        refused(&cwd, "dd of=/tmp/out");
        allowed(&cwd, "dd of=note.txt");
        refused(&cwd, "rm -- /etc/passwd");
        allowed(&cwd, "rm -- note.txt");
        refused(&cwd, "rm ~/secret");
        refused(&cwd, "rm //");
        refused(&cwd, "rm /*");
        allowed(&cwd, "echo \"hello world\"");
        allowed(&cwd, "echo hello\\ world");
        assert!(command_pushes("echo \"$(git push)\""));
    }

    fn nest_subst(inner: &str, depth: usize) -> String {
        let mut command = inner.to_string();
        for _ in 0..depth {
            let escaped = command.replace('\\', "\\\\").replace('"', "\\\"");
            command = format!("echo \"$({escaped})\"");
        }
        command
    }

    #[test]
    fn command_checks_cover_parser_and_boundary_mutants() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        std::fs::write(cwd.join("note.txt"), b"ok").unwrap_or_else(|err| panic!("write: {err}"));
        std::fs::write(cwd.join("-note.txt"), b"ok").unwrap_or_else(|err| panic!("dash: {err}"));
        std::fs::write(cwd.join("note\n.txt"), b"ok").unwrap_or_else(|err| panic!("nl: {err}"));

        assert!(command_pushes("git --no-pager push"));
        assert!(command_pushes("git -p push origin"));
        assert!(!command_pushes("git --no-pager status"));

        assert!(workspace_file(&cwd, "-note.txt").is_none());
        assert!(workspace_file(&cwd, "note\n.txt").is_none());
        assert!(workspace_file(&cwd, "note?.txt").is_none());

        allowed(&cwd, "echo \"a\\\\$HOME\"");
        allowed(&cwd, "echo \"a\\\"b\"");
        refused_opaque(&cwd, "echo \"a\\\"\" $HOME");

        refused(&cwd, &nest_subst("rm -rf /", 8));
        refused(&cwd, &nest_subst("rm -rf /", 9));
        allowed(&cwd, &nest_subst("echo hello", 8));
        refused(&cwd, &nest_subst("echo hello", 9));
        assert!(!needs_destructive_ask(&cwd, &nest_subst("echo hello", 8)));
        assert!(needs_destructive_ask(&cwd, &nest_subst("echo hello", 9)));

        assert!(needs_destructive_ask(&cwd, "echo hi > note.txt > /tmp/out"));
        assert!(needs_destructive_ask(&cwd, "git -Crepo status"));
        assert!(needs_destructive_ask(&cwd, "git -c alias.x=y status"));
        assert!(needs_destructive_ask(&cwd, "sh -c 'echo $HOME'"));
        assert!(needs_destructive_ask(&cwd, "sh -c 'echo `pwd`'"));
        refused_opaque(&cwd, "sh -c 'echo $HOME'");
        refused_opaque(&cwd, "sh -c 'echo `pwd`'");

        match check_command(&cwd, "env") {
            Ok(()) => {}
            Err(err) => panic!("env: {err}"),
        }
        refused(&cwd, "env -i rm -rf /");
        refused(&cwd, "env -- rm -rf /");
        refused(&cwd, "env -C /tmp rm -rf /");
        refused(&cwd, "command -- rm -rf /");
        refused(&cwd, "busybox -- rm -rf /");
        refused(&cwd, "FOO_BAR=1 rm -rf /");
        allowed(&cwd, "1FOO=bar echo hi");
        refused(&cwd, "mkfs /dev/sda");

        refused(&cwd, "find . -delete");
        refused_opaque(&cwd, "find ( -delete");
        allowed(&cwd, "find . -name '*.o'");
        refused(&cwd, "rm -- /etc/passwd");
        allowed(&cwd, "rm -- note.txt");
        refused(&cwd, "rm - -- /etc/passwd");

        refused_opaque(&cwd, "rm `echo /etc/passwd`");
        refused_opaque(&cwd, "rm $(echo /etc/passwd)");
        refused_opaque(&cwd, "rm $HOME/secret");
        refused(&cwd, "rm ~/secret");
        refused(&cwd, "rm //");
        refused(&cwd, "rm /");
        refused(&cwd, "rm /*");
        refused(&cwd, "rm ./*");
        allowed(&cwd, "rm sub/*");

        let outside = std::env::temp_dir().join(format!("harn-ws-link-{}", std::process::id()));
        std::fs::write(&outside, b"no").unwrap_or_else(|err| panic!("outside: {err}"));
        std::os::unix::fs::symlink(&outside, cwd.join("escape"))
            .unwrap_or_else(|err| panic!("symlink: {err}"));
        refused(&cwd, "rm escape");
        let _ = std::fs::remove_file(&outside);

        assert!(command_pushes("echo \"`git push`\""));
        assert!(command_pushes("echo \"$(git push)\""));
        assert!(!command_pushes("echo $git"));
        refused(&cwd, "echo \"$(rm -rf /)\"");
        refused(&cwd, "echo \"`rm -rf /`\"");

        assert!(needs_destructive_ask(
            &cwd,
            "echo hi > note.txt >> /tmp/out"
        ));
        match check_command(&cwd, "command") {
            Ok(()) => {}
            Err(err) => panic!("command: {err}"),
        }
        match check_command(&cwd, "busybox") {
            Ok(()) => {}
            Err(err) => panic!("busybox: {err}"),
        }
        refused(&cwd, "command -p rm -rf /");
        refused(&cwd, "exec rm -rf /");
        allowed(&cwd, "1FOO=bar rm /etc/passwd");
        refused(&cwd, "find /tmp -delete");
        refused(&cwd, "find . ! -delete");
        allowed(&cwd, "rm -- -note.txt");
        refused(&cwd, "rm -- - /etc/passwd");
        assert!(workspace_file(&cwd, "$HOME/note.txt").is_none());
        assert!(workspace_file(&cwd, "note`.txt").is_none());
        refused(&cwd, "rm /tmp/note?");
        refused(&cwd, "rm /tmp/note[");
        allowed(&cwd, "rm note?");
        allowed(&cwd, "echo \"$HOME\"; echo hi");
        assert!(!command_pushes("echo \"$HOME\"; git status"));
        assert!(command_pushes("echo \"$HOME\"; git push"));
    }

    fn words(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_string()).collect()
    }

    #[test]
    fn command_checks_cover_remaining_sandbox_mutants() {
        let dir = temp_dir();
        let cwd = canonical(&dir.0);
        std::fs::write(cwd.join("note.txt"), b"ok").unwrap_or_else(|err| panic!("write: {err}"));
        std::fs::write(cwd.join("note$x.txt"), b"ok").unwrap_or_else(|err| panic!("dollar: {err}"));
        std::fs::write(cwd.join("note`.txt"), b"ok").unwrap_or_else(|err| panic!("tick: {err}"));

        assert!(needs_destructive_ask(&cwd, "> /tmp/out"));
        assert!(!needs_destructive_ask(&cwd, "> note.txt"));
        refused(&cwd, "command -p -v rm -rf /");
        refused(&cwd, "busybox -foo -bar rm -rf /");
        allowed(&cwd, "find . -exec echo file");
        allowed(&cwd, "find . -execdir echo file");
        assert!(command_wipes(&cwd, &words(&["find", "(", "-delete"])));
        assert!(command_wipes(&cwd, &words(&["find", "!", "-delete"])));
        assert!(command_wipes(&cwd, &words(&["find", ",", "-delete"])));
        refused(&cwd, &format!("rm -- -/{}etc/passwd", "../".repeat(16)));
        assert!(command_wipes(&cwd, &words(&["rm", "note$x.txt"])));
        assert!(command_wipes(&cwd, &words(&["rm", "note`.txt"])));
        assert!(workspace_file(&cwd, "note$x.txt").is_none());
        assert!(workspace_file(&cwd, "note`.txt").is_none());
        refused(&cwd, "rm -rf ?");
        refused(&cwd, "rm -rf [x]");

        match single_command("echo hello") {
            Some(parsed) => assert_eq!(parsed, words(&["echo", "hello"])),
            None => panic!("plain command"),
        }
        match single_command("echo $HOME") {
            Some(parsed) => assert_eq!(parsed, words(&["echo", "$HOME"])),
            None => panic!("dollar word"),
        }
        assert!(single_command("echo `pwd`").is_none());
        assert!(single_command("echo $(pwd)").is_none());

        assert!(command_pushes("echo \"$(true)\"; git push"));
        assert!(command_pushes("echo \"`true`\"; git push"));
        refused(&cwd, "echo \"$(true)\"; rm -rf /");
        refused(&cwd, "echo \"`true`\"; rm -rf /");
        refused_opaque(&cwd, "echo \"$( (true) && rm -rf / )\"");
        refused_opaque(&cwd, "echo \"$(echo $(rm -rf /))\"");
        assert!(command_pushes("echo \"$(git pu\\sh)\""));
        refused(&cwd, "echo \"$(rm -rf \\/)\"");
        assert!(command_pushes("echo \"$(echo ')'; git push)\""));
        refused(&cwd, "echo \"$(echo ')'; rm -rf /)\"");
        assert!(command_pushes("echo \"`git pu\\sh`\""));
        assert!(command_pushes("echo \"$(git push)\""));
        assert!(!command_pushes("echo \"$(git status)\""));
        refused(&cwd, "echo \"`rm -rf /`\"");
        allowed(&cwd, "echo \"hello\\`world\"");
        allowed(&cwd, "echo \"$(echo hi)\" tail");
    }

    fn parsed_eq(input: &str, commands: &[&[&str]], nested: &[&str]) {
        let parsed = parse(input);
        let expect_commands: Vec<Vec<String>> = commands
            .iter()
            .map(|command| command.iter().map(|word| (*word).to_string()).collect())
            .collect();
        let expect_nested: Vec<String> = nested.iter().map(|item| (*item).to_string()).collect();
        assert_eq!(parsed.commands, expect_commands, "{input}");
        assert_eq!(parsed.nested, expect_nested, "{input}");
    }

    #[test]
    fn parser_records_nested_text_and_the_following_command() {
        parsed_eq("echo \"hello\\\\world\"", &[&["echo", "hello\\world"]], &[]);
        parsed_eq("echo \"hello\\`world\"", &[&["echo", "hello`world"]], &[]);
        parsed_eq("echo \"`git push`\"", &[&["echo"]], &["git push"]);
        parsed_eq("echo \"`git pu\\sh`\"", &[&["echo"]], &["git pu\\sh"]);
        parsed_eq("echo \"`foo\\\\`\"", &[&["echo"]], &["foo\\\\"]);
        parsed_eq("echo \"`foo\\`\"", &[&["echo"]], &["foo\\`\""]);
        parsed_eq("echo \"$(git push)\"", &[&["echo"]], &["git push"]);
        parsed_eq("echo \"$(git pu\\sh)\"", &[&["echo"]], &["git pu\\sh"]);
        parsed_eq(
            "echo \"$(echo ')'; git push)\"",
            &[&["echo"]],
            &["echo ')'; git push"],
        );
        parsed_eq(
            "echo \"$( (true) && git push )\"",
            &[&["echo"]],
            &[" (true) && git push "],
        );
        parsed_eq(
            "echo \"$(echo $(git push))\"",
            &[&["echo"]],
            &["echo $(git push)"],
        );
        parsed_eq(
            "echo \"$(true)\"; git push",
            &[&["echo"], &["git", "push"]],
            &["true"],
        );
        parsed_eq(
            "echo \"`true`\"; git push",
            &[&["echo"], &["git", "push"]],
            &["true"],
        );
        parsed_eq("echo \"$(true)\" tail", &[&["echo", "tail"]], &["true"]);
        parsed_eq("$(git push)", &[], &["git push"]);
        parsed_eq("`git push`", &[], &["git push"]);
        parsed_eq("echo \"$(foo\\)\"", &[&["echo"]], &["foo\\)\""]);
        parsed_eq("echo \"$(foo\\\\)\"", &[&["echo"]], &["foo\\\\"]);
        parsed_eq("echo \"$(foo')'bar)\"", &[&["echo"]], &["foo')'bar"]);
        parsed_eq("echo \"$(foo'bar)\"", &[&["echo"]], &["foo'bar)\""]);
        parsed_eq("echo \"$(foo\\\")\"", &[&["echo"]], &["foo\\\""]);
        let _ = parse("`\\");
        let _ = parse("$(\\");
        let _ = parse("echo \"`\\");
        let _ = parse("echo \"$(\\");
    }
}
