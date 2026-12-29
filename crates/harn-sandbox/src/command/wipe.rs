use super::invocation_substitution::Parsed;
use super::*;

pub(super) fn wipes(cwd: &Path, inv: &Invocation) -> bool {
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

pub(super) fn find_wipes(cwd: &Path, inv: &Invocation) -> bool {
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

pub(super) fn dd_wipes(cwd: &Path, inv: &Invocation) -> bool {
    inv.args.iter().any(|arg| {
        let Some(path) = arg.strip_prefix("of=") else {
            return false;
        };
        path.starts_with("/dev") || !matches!(classify(cwd, path), Place::Inside)
    })
}

pub(super) fn operands(args: &[String]) -> Vec<String> {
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

pub(super) fn classify(cwd: &Path, raw: &str) -> Place {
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

pub(super) fn classify_glob(cwd: &Path, raw: &str) -> Place {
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

pub(super) fn locate(cwd: &Path, raw: &str) -> PathBuf {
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

pub(super) fn is_symlink(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_symlink(),
        Err(_) => false,
    }
}

pub(super) fn parse(input: &str) -> Parsed {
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

impl Parser<'_> {
    pub(super) fn run(&mut self) {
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

    pub(super) fn peek(&self) -> Option<char> {
        self.chars.get(self.index).copied()
    }

    pub(super) fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.index += 1;
        Some(ch)
    }

    pub(super) fn flush_word(&mut self) {
        if !self.word.is_empty() {
            self.words.push(std::mem::take(&mut self.word));
        }
    }

    pub(super) fn flush_command(&mut self) {
        self.flush_word();
        if !self.words.is_empty() {
            self.commands.push(std::mem::take(&mut self.words));
        }
    }

    pub(super) fn single_quote(&mut self) {
        self.index += 1;
        while let Some(ch) = self.bump() {
            if ch == '\'' {
                break;
            }
            self.word.push(ch);
        }
    }

    pub(super) fn double_quote(&mut self) {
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

    pub(super) fn backtick(&mut self) {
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
}
