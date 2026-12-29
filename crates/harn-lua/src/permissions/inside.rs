use super::*;

pub(super) fn compile_command(pattern: &str) -> Result<Regex, LuaError> {
    if pattern.len() > MAX_PATTERN {
        return Err(LuaError::Message("command pattern is too long".to_string()));
    }
    let translated = translate_percent_escapes(pattern);
    Regex::new(&translated)
        .map_err(|error| LuaError::Message(format!("invalid command pattern: {error:?}")))
}

pub(super) fn translate_percent_escapes(pattern: &str) -> String {
    let mut out = String::new();
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            if let Some(next) = chars.next() {
                out.push('\\');
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub(super) fn parse_preset(name: &str) -> Result<Preset, LuaError> {
    match name {
        "strict" => Ok(Preset::Strict),
        "balanced" => Ok(Preset::Balanced),
        "trusting" => Ok(Preset::Trusting),
        other => Err(LuaError::Message(format!("unknown preset {other}"))),
    }
}

impl Rule {
    pub(super) fn matches(&self, query: &Query<'_>) -> bool {
        if !tool_matches(&self.tool, query.tool) {
            return false;
        }
        if let Some(gate) = &self.command {
            let Some(command) = query.command else {
                return false;
            };
            let matched = match gate {
                CommandGate::Pattern(pattern) => pattern.is_match(command),
                CommandGate::CargoTask => cargo_task(command),
            };
            if !matched {
                return false;
            }
        }
        if let Some(resource) = &self.resource
            && !resource_matches(resource, query.resource)
        {
            return false;
        }
        match self.place {
            None => true,
            Some(Place::Inside) => {
                !query.paths.is_empty()
                    && query
                        .paths
                        .iter()
                        .all(|path| path_is_inside(path, query.project, query.config_dir))
            }
            Some(Place::Outside) => query
                .paths
                .iter()
                .any(|path| !path_is_inside(path, query.project, query.config_dir)),
        }
    }
}

pub(super) fn tool_matches(rule: &str, tool: &str) -> bool {
    rule == "*" || rule == tool || rule == tool_group(tool)
}

/// Group name used by presets.
pub fn tool_group(tool: &str) -> &'static str {
    match tool {
        "read" | "ls" | "grep" => "read",
        "write" | "apply_patch" | "delete" => "edit",
        "shell" | "process_start" | "process_restart" => "execute",
        "fetch" => "fetch",
        _ => "other",
    }
}

pub(super) fn resource_matches(pattern: &str, value: &str) -> bool {
    pattern == "*"
        || pattern == value
        || pattern.strip_suffix("/**").is_some_and(|prefix| {
            let prefix = prefix.trim_end_matches('/');
            value == prefix
                || value
                    .strip_prefix(prefix)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        })
}

pub(super) fn cargo_task(command: &str) -> bool {
    if has_shell_operator(command) {
        return false;
    }
    let mut words = command.split_whitespace();
    let Some(program) = words.next() else {
        return false;
    };
    let Some(task) = words.next() else {
        return false;
    };
    program == "cargo" && matches!(task, "test" | "build" | "check")
}

pub(super) fn has_shell_operator(command: &str) -> bool {
    command.chars().any(|ch| {
        matches!(
            ch,
            '&' | '|' | ';' | '`' | '$' | '<' | '>' | '(' | ')' | '\n' | '\r'
        )
    })
}

pub(super) fn path_is_inside(path: &Path, project: &Path, config: Option<&Path>) -> bool {
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        project.join(path)
    };
    let Some(resolved) = resolve_inside(&full, project) else {
        return false;
    };
    if let Some(config) = config
        && inside_dir(&resolved, &full, config)
    {
        return false;
    }
    true
}

pub(super) fn resolve_inside(full: &Path, project: &Path) -> Option<PathBuf> {
    let project_real = canonicalize_existing(project)?;
    let (ancestor, remainder) = deepest_existing(full)?;
    let ancestor_real = canonicalize_existing(&ancestor)?;
    if !ancestor_real.starts_with(&project_real) {
        return None;
    }
    let mut resolved = ancestor_real;
    for component in remainder.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => return None,
            Component::Normal(part) => resolved.push(part),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    resolved.starts_with(&project_real).then_some(resolved)
}

pub(super) fn deepest_existing(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut current = path.to_path_buf();
    let mut popped = Vec::new();
    loop {
        if current.as_os_str().is_empty() {
            return None;
        }
        if current.exists() {
            popped.reverse();
            let mut remainder = PathBuf::new();
            for part in popped {
                remainder.push(part);
            }
            return Some((current, remainder));
        }
        let name = current.file_name()?.to_os_string();
        popped.push(name);
        if !current.pop() {
            return None;
        }
    }
}

pub(super) fn canonicalize_existing(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

pub(super) fn inside_dir(resolved: &Path, full: &Path, dir: &Path) -> bool {
    if let Some(real) = canonicalize_existing(dir) {
        return resolved.starts_with(&real);
    }
    normalize(full).starts_with(normalize(dir))
}

pub(super) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Parse a fallback token.
pub fn parse_outcome(value: &str) -> Result<Outcome, LuaError> {
    match value {
        "allow" => Ok(Outcome::Allow),
        "deny" => Ok(Outcome::Deny),
        "ask" | "me" => Ok(Outcome::Ask),
        other => Err(LuaError::Message(format!("unknown decision {other}"))),
    }
}

/// Parse `inside` or `outside`.
pub fn parse_place(inside: Option<&str>, outside: Option<&str>) -> Result<Option<Place>, LuaError> {
    if inside.is_some() && outside.is_some() {
        return Err(LuaError::Message(
            "a rule cannot set inside and outside".to_string(),
        ));
    }
    match (inside, outside) {
        (Some("workspace"), None) => Ok(Some(Place::Inside)),
        (None, Some("workspace")) => Ok(Some(Place::Outside)),
        (None, None) => Ok(None),
        _ => Err(LuaError::Message(
            "inside and outside accept workspace".to_string(),
        )),
    }
}
