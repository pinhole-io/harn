//! Refuse a shell command that wipes `/` or leaves the workspace.
//!
//! The check runs before the process starts. A hit does not spawn.

use std::path::{Component, Path, PathBuf};

const REFUSED: &str = "destructive command";
const MAX_DEPTH: usize = 8;

/// Return an error when `command` would wipe `/`, the workspace, or a path
/// outside `cwd`. `cwd` is the workspace root.
pub fn check_command(cwd: &Path, command: &str) -> Result<(), String> {
    check_script(cwd, command, 0)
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
        Err(_) => Some(located),
    }
}

fn check_script(cwd: &Path, command: &str, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return refused();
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

fn check_one(cwd: &Path, words: &[String], depth: usize) -> Result<(), String> {
    if words.iter().any(|word| word == "--no-preserve-root") {
        return refused();
    }
    let Some(inv) = invocation(words) else {
        return Ok(());
    };
    if leaves_workspace(cwd, &inv) || wipes(cwd, &inv) {
        return refused();
    }
    nested_shell(cwd, &inv, depth)
}

fn nested_shell(cwd: &Path, inv: &Invocation, depth: usize) -> Result<(), String> {
    match inv.program.as_str() {
        "eval" => refused(),
        "sh" | "bash" | "dash" | "zsh" | "ksh" | "ash" => {
            let Some(flag) = inv.args.iter().position(|arg| arg == "-c") else {
                return Ok(());
            };
            let Some(script) = inv.args.get(flag + 1) else {
                return refused();
            };
            if script.contains('$') || script.contains('`') {
                return refused();
            }
            check_script(cwd, script, depth + 1)
        }
        _ => Ok(()),
    }
}

fn refused() -> Result<(), String> {
    Err(REFUSED.to_string())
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
                    if token.starts_with('-') || is_assignment(token) {
                        index += 1;
                        continue;
                    }
                    break;
                }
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
            "nice" | "time" | "stdbuf" => {
                index += 1;
                while index < words.len() && words[index].starts_with('-') {
                    let flag = words[index].as_str();
                    index += 1;
                    if matches!(flag, "-n" | "--adjustment" | "-o" | "--output") {
                        index += 1;
                    }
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
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                acc.pop();
            }
            Component::Normal(name) => {
                acc.push(name);
                if !last && is_symlink(&acc) {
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
                    self.index += 1;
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
            Err(err) => assert_eq!(err, "destructive command"),
        }
    }

    fn allowed(cwd: &Path, command: &str) {
        match check_command(cwd, command) {
            Ok(()) => {}
            Err(err) => panic!("refused {command}: {err}"),
        }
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
        refused(cwd, "echo $(rm -rf /)");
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
}
