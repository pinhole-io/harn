use super::*;

pub(super) fn nested_shell(cwd: &Path, inv: &Invocation, depth: usize) -> Result<(), SandboxError> {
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

pub(super) fn refused() -> Result<(), SandboxError> {
    Err(SandboxError::DestructiveCommand)
}

pub(super) struct Invocation {
    pub(super) program: String,
    pub(super) args: Vec<String>,
}

pub(super) fn invocation(words: &[String]) -> Option<Invocation> {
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

pub(super) fn is_assignment(word: &str) -> bool {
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

pub(super) fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

pub(super) fn leaves_workspace(cwd: &Path, inv: &Invocation) -> bool {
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

#[derive(Clone, Copy)]
pub(super) enum Place {
    Inside,
    Here,
    Outside,
    Root,
}

pub(super) struct Parsed {
    pub(super) commands: Vec<Vec<String>>,
    pub(super) nested: Vec<String>,
}

impl Parser<'_> {
    pub(super) fn substitution(&mut self) {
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
