use super::dir::{
    accept_id, drop_other_files, ensure_dir, load_dir, push_dir, real_dir, require_body,
    require_description, write_private,
};
use super::path_segment::{label_or, parse_paths, require_paths};
use super::*;

pub(super) fn project_rules_dir() -> PathBuf {
    workspace_root().join(".harn").join("rules")
}

/// Directory relative tool paths start from.
/// `HARN_WORKSPACE` when that variable is set.
/// Otherwise the directory that started this process.
pub(crate) fn workspace_root() -> PathBuf {
    #[cfg(test)]
    if let Some(path) = TEST_WORKSPACE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
    {
        return path;
    }
    match std::env::var("HARN_WORKSPACE") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim()),
        _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}

pub(super) fn load(user_dir: &Path, project_dir: &Path) -> Catalog {
    let mut catalog = Catalog {
        rules: BTreeMap::new(),
        body_bytes: 0,
    };
    load_dir(&mut catalog, project_dir, true);
    load_dir(&mut catalog, user_dir, false);
    catalog
}

pub(super) fn insert_rule(catalog: &mut Catalog, rule: Rule) {
    let len = rule.body.len();
    let old = catalog
        .rules
        .get(&rule.id)
        .map(|existing| existing.body.len())
        .unwrap_or(0);
    let next = catalog.body_bytes.saturating_sub(old).saturating_add(len);
    if next > MAX_BODY_BYTES {
        return;
    }
    catalog.body_bytes = next;
    catalog.rules.insert(rule.id.clone(), rule);
}

pub(super) fn read_rule(path: &Path) -> Option<Rule> {
    let name = path.file_name()?.to_str()?;
    if name.starts_with('.') || !supported(name) {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    if meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let (front, body) = split_frontmatter(&raw);
    let body = body.trim();
    if body.is_empty() || body.contains('\0') {
        return None;
    }
    let stem = Path::new(name).file_stem().and_then(|s| s.to_str())?;
    let id = label_or(front.id.as_deref(), stem)?;
    let category = label_or(front.category.as_deref(), "general")?;
    Some(Rule {
        id,
        category,
        always_apply: front.always_apply,
        description: clean_description(&front.description),
        paths: front.paths,
        body: body.to_string(),
    })
}

pub(super) fn supported(name: &str) -> bool {
    matches!(
        Path::new(name).extension().and_then(|ext| ext.to_str()),
        Some("md" | "mdc" | "txt")
    )
}

pub(super) struct Front {
    pub(super) id: Option<String>,
    pub(super) category: Option<String>,
    pub(super) always_apply: bool,
    pub(super) description: String,
    pub(super) paths: Vec<String>,
}

pub(super) fn split_frontmatter(raw: &str) -> (Front, &str) {
    let trimmed = raw.trim_start();
    let Some(rest) = trimmed.strip_prefix("---") else {
        return (Front::empty(), raw.trim());
    };
    let rest = rest.trim_start_matches(['\r', '\n']);
    let Some(end) = rest.find("\n---") else {
        return (Front::empty(), raw.trim());
    };
    let front = &rest[..end];
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']);
    (parse_front(front), body)
}

impl Front {
    pub(super) fn empty() -> Self {
        Self {
            id: None,
            category: None,
            always_apply: false,
            description: String::new(),
            paths: Vec::new(),
        }
    }
}

pub(super) fn parse_front(front: &str) -> Front {
    let mut meta = Front::empty();
    for line in front.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        match key.as_str() {
            "id" => meta.id = Some(unquote(value).to_string()),
            "category" => meta.category = Some(unquote(value).to_string()),
            "alwaysapply" => meta.always_apply = parse_bool(unquote(value)),
            "description" => meta.description = unquote(value).to_string(),
            "paths" => meta.paths = parse_paths(value),
            _ => {}
        }
    }
    meta
}

pub(super) fn unquote(value: &str) -> &str {
    value.trim_matches(|c| c == '"' || c == '\'')
}

pub(super) fn parse_bool(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "true" | "yes" | "1" | "on"
    )
}

pub(super) fn clean_description(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_DESCRIPTION
        || trimmed.chars().any(char::is_control)
    {
        return String::new();
    }
    trimmed.to_string()
}

/// User rules, then project rules. A missing directory is an empty tier.
pub fn list_prompt_rules() -> Result<Vec<PromptRule>, RuleWriteError> {
    list_in(&user_rules_dir(), &project_rules_dir())
}

/// Write one user rule as `{id}.md`. A symlink at that path is refused.
pub fn put_prompt_rule(
    id: &str,
    mode: RuleMode,
    description: &str,
    paths: &[String],
    body: &str,
) -> Result<(), RuleWriteError> {
    put_in(&user_rules_dir(), id, mode, description, paths, body)
}

/// Remove the user file for `id`. A symlink is refused.
pub fn delete_prompt_rule(id: &str) -> Result<(), RuleWriteError> {
    delete_in(&user_rules_dir(), id)
}

pub(super) fn list_in(
    user_dir: &Path,
    project_dir: &Path,
) -> Result<Vec<PromptRule>, RuleWriteError> {
    let mut rules = Vec::new();
    push_dir(&mut rules, user_dir, true)?;
    push_dir(&mut rules, project_dir, false)?;
    Ok(rules)
}

pub(super) fn put_in(
    dir: &Path,
    id: &str,
    mode: RuleMode,
    description: &str,
    paths: &[String],
    body: &str,
) -> Result<(), RuleWriteError> {
    let id = accept_id(id)?;
    let description = match mode {
        RuleMode::Choice => require_description(description)?,
        RuleMode::Always | RuleMode::Paths => String::new(),
    };
    let paths = match mode {
        RuleMode::Paths => require_paths(paths)?,
        RuleMode::Always | RuleMode::Choice => Vec::new(),
    };
    let body = require_body(body)?;
    let rendered = render_rule_file(&id, mode, &description, &paths, &body);
    if rendered.len() as u64 > MAX_FILE_BYTES {
        return Err(RuleWriteError::TooLarge);
    }
    let dir = ensure_dir(dir)?;
    let dest = dir.join(format!("{id}.md"));
    if dest.parent() != Some(dir.as_path()) {
        return Err(RuleWriteError::InvalidId);
    }
    if let Ok(meta) = std::fs::symlink_metadata(&dest)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(RuleWriteError::Io);
    }
    write_private(&dest, &rendered)?;
    drop_other_files(&dir, &id, &dest)?;
    Ok(())
}

pub(super) fn delete_in(dir: &Path, id: &str) -> Result<(), RuleWriteError> {
    let id = accept_id(id)?;
    let dir = real_dir(dir)?;
    let path = find_rule_file(&dir, &id)?;
    std::fs::remove_file(&path).map_err(|_| RuleWriteError::Io)
}

pub(super) fn render_rule_file(
    id: &str,
    mode: RuleMode,
    description: &str,
    paths: &[String],
    body: &str,
) -> String {
    let mut file = String::from("---\n");
    file.push_str("id: ");
    file.push_str(id);
    file.push('\n');
    match mode {
        RuleMode::Always => file.push_str("alwaysApply: true\n"),
        RuleMode::Choice => {
            file.push_str("description: ");
            file.push_str(description);
            file.push('\n');
        }
        RuleMode::Paths => {
            let encoded = serde_json::to_string(paths).unwrap_or_else(|_| "[]".to_string());
            file.push_str("paths: ");
            file.push_str(&encoded);
            file.push('\n');
        }
    }
    file.push_str("---\n");
    file.push_str(body);
    file.push('\n');
    file
}

pub(super) fn find_rule_file(dir: &Path, id: &str) -> Result<PathBuf, RuleWriteError> {
    let mut found = None;
    for path in rule_files(dir)? {
        let meta = std::fs::symlink_metadata(&path).map_err(|_| RuleWriteError::Io)?;
        if meta.file_type().is_symlink() {
            if path.file_stem().and_then(|stem| stem.to_str()) == Some(id) {
                return Err(RuleWriteError::Io);
            }
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let Some(rule) = read_rule(&path) else {
            continue;
        };
        if rule.id == id {
            found = Some(path);
            break;
        }
    }
    found.ok_or(RuleWriteError::NotFound)
}

pub(super) fn rule_files(dir: &Path) -> Result<Vec<PathBuf>, RuleWriteError> {
    let entries = std::fs::read_dir(dir).map_err(|_| RuleWriteError::Io)?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| RuleWriteError::Io)?;
        paths.push(entry.path());
    }
    paths.sort();
    Ok(paths)
}
