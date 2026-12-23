//! Markdown rules that join the system prompt.
//!
//! Files live in `~/.harn/rules` and `<workspace>/.harn/rules`.
//! `HARN_HOME` replaces `~/.harn`. `HARN_RULES_DIR` replaces the user rules directory.
//! A user file with the same id keeps its body. A project file does not replace it.
//!
//! `alwaysApply: true` is always attached. A `paths` glob is attached when
//! the user text contains an `@path` that matches. A `description` with no
//! paths joins a choice block. Other rules stay out.

use std::collections::BTreeMap;
use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

const MAX_FILE_BYTES: u64 = 64 * 1024;
const MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_DESCRIPTION: usize = 512;
const MAX_PATHS: usize = 32;
const MAX_PATH_LEN: usize = 256;
const MAX_LABEL: usize = 64;

/// How a saved rule joins the prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleMode {
    /// The body joins every prompt.
    Always,
    /// The model follows the rule when the description fits.
    Choice,
    /// The body joins when an `@path` matches.
    Paths,
}

/// One rule file the desk can show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptRule {
    /// File id. This is the file stem.
    pub id: String,
    /// How the rule joins the prompt.
    pub mode: RuleMode,
    /// When a choice rule fits. Empty for the other modes.
    pub description: String,
    /// Globs for a path rule.
    pub paths: Vec<String>,
    /// Rule text.
    pub body: String,
    /// `true` when the file is in the user rules directory.
    pub editable: bool,
}

/// Failure while listing, saving, or deleting a rule file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleWriteError {
    /// The id is empty, too long, or a path.
    InvalidId,
    /// The body is empty or contains a null.
    InvalidBody,
    /// The description is empty or contains a control character.
    InvalidDescription,
    /// A path rule has no usable path.
    InvalidPaths,
    /// The rendered file is over 64 KiB.
    TooLarge,
    /// The user directory has no file with this id.
    NotFound,
    /// The directory is a symlink, or the write failed.
    Io,
}

impl RuleWriteError {
    /// A static message. It names no path and no file text.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidId => "invalid rule id",
            Self::InvalidBody => "invalid rule text",
            Self::InvalidDescription => "invalid rule description",
            Self::InvalidPaths => "invalid rule paths",
            Self::TooLarge => "rule file is too large",
            Self::NotFound => "rule not found",
            Self::Io => "rule file is unavailable",
        }
    }
}

struct Rule {
    id: String,
    category: String,
    always_apply: bool,
    description: String,
    paths: Vec<String>,
    body: String,
}

struct Catalog {
    rules: BTreeMap<String, Rule>,
    body_bytes: usize,
}

/// Stable rules, choice rules, and path-matched rules for one turn.
pub(crate) struct RuleBlocks {
    pub(crate) stable: Option<String>,
    pub(crate) choice: Option<String>,
    pub(crate) matched: Option<String>,
}

struct CacheEntry {
    user_dir: PathBuf,
    project_dir: PathBuf,
    user_stamp: String,
    project_stamp: String,
    catalog: Arc<Catalog>,
}

fn catalog_cache() -> &'static Mutex<Option<CacheEntry>> {
    static CACHE: OnceLock<Mutex<Option<CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Render the rules that apply to one user turn.
pub(crate) fn active_rules(user_text: &str) -> RuleBlocks {
    blocks_for(user_text, &user_rules_dir(), &project_rules_dir())
}

pub(crate) fn blocks_for(user_text: &str, user_dir: &Path, project_dir: &Path) -> RuleBlocks {
    let catalog = cached_catalog(user_dir, project_dir);
    split_rules(&catalog, user_text)
}

#[cfg(test)]
fn render(base: &str, user_text: &str, user_dir: &Path, project_dir: &Path) -> String {
    let blocks = blocks_for(user_text, user_dir, project_dir);
    let Some(rules) = join_blocks(&blocks) else {
        return base.to_string();
    };
    format!("{base}\n\n{rules}")
}

fn split_rules(catalog: &Catalog, user_text: &str) -> RuleBlocks {
    let stable = catalog.always_rules();
    let choice = catalog.choice_rules();
    let matched = catalog.matched_rules(user_text);
    if !stable.is_empty() || !choice.is_empty() || !matched.is_empty() {
        tracing::debug!(
            stable = stable.len(),
            choice = choice.len(),
            matched = matched.len(),
            "prompt rules"
        );
    }
    RuleBlocks {
        stable: format_rules(&stable),
        choice: format_choice(&choice),
        matched: format_rules(&matched),
    }
}

#[cfg(test)]
fn join_blocks(blocks: &RuleBlocks) -> Option<String> {
    match (&blocks.stable, &blocks.choice, &blocks.matched) {
        (None, None, None) => None,
        (Some(stable), None, None) => Some(stable.clone()),
        (None, Some(choice), None) => Some(choice.clone()),
        (None, None, Some(matched)) => Some(matched.clone()),
        (Some(stable), None, Some(matched)) => {
            let mut joined = stable.clone();
            if let Some(rest) = matched.strip_prefix("## Active rules\n") {
                joined.push_str(rest);
            } else {
                joined.push_str(matched);
            }
            Some(joined)
        }
        (stable, Some(choice), matched) => {
            let mut joined = String::new();
            if let Some(stable) = stable {
                joined.push_str(stable);
                joined.push_str("\n\n");
            }
            joined.push_str(choice);
            if let Some(matched) = matched {
                joined.push_str("\n\n");
                joined.push_str(matched);
            }
            Some(joined)
        }
    }
}

fn format_rules(chosen: &[&Rule]) -> Option<String> {
    if chosen.is_empty() {
        return None;
    }
    let mut prompt = String::from("## Active rules\n");
    for rule in chosen {
        prompt.push_str("\n### ");
        prompt.push_str(&rule.id);
        prompt.push_str(" (");
        prompt.push_str(&rule.category);
        prompt.push_str(")\n\n");
        prompt.push_str(rule.body.trim());
        prompt.push('\n');
    }
    Some(prompt)
}

fn format_choice(chosen: &[&Rule]) -> Option<String> {
    if chosen.is_empty() {
        return None;
    }
    let mut prompt = String::from(
        "## Rules to choose\nFollow a rule only when its description fits the request.\n",
    );
    for rule in chosen {
        prompt.push_str("\n### ");
        prompt.push_str(&rule.id);
        prompt.push_str(" (");
        prompt.push_str(&rule.category);
        prompt.push_str(")\n\n");
        prompt.push_str(rule.description.trim());
        prompt.push_str("\n\n");
        prompt.push_str(rule.body.trim());
        prompt.push('\n');
    }
    Some(prompt)
}

fn cached_catalog(user_dir: &Path, project_dir: &Path) -> Arc<Catalog> {
    let user_stamp = directory_stamp(user_dir);
    let project_stamp = directory_stamp(project_dir);
    let guard = match catalog_cache().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(entry) = guard.as_ref()
        && entry.user_dir == user_dir
        && entry.project_dir == project_dir
        && entry.user_stamp == user_stamp
        && entry.project_stamp == project_stamp
    {
        return Arc::clone(&entry.catalog);
    }
    drop(guard);
    let catalog = Arc::new(load(user_dir, project_dir));
    let mut guard = match catalog_cache().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    *guard = Some(CacheEntry {
        user_dir: user_dir.to_path_buf(),
        project_dir: project_dir.to_path_buf(),
        user_stamp,
        project_stamp,
        catalog: Arc::clone(&catalog),
    });
    catalog
}

fn directory_stamp(dir: &Path) -> String {
    let mut parts = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return format!("missing:{}", dir.display());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !supported(name) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        parts.push(format!("{}:{modified}:{}", path.display(), meta.len()));
    }
    parts.sort();
    parts.join("\n")
}

fn user_rules_dir() -> PathBuf {
    if let Ok(value) = std::env::var("HARN_RULES_DIR") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    harn_home().join("rules")
}

#[cfg(test)]
static TEST_HARN_HOME: Mutex<Option<PathBuf>> = Mutex::new(None);
#[cfg(test)]
static TEST_WORKSPACE: Mutex<Option<PathBuf>> = Mutex::new(None);

#[cfg(test)]
pub(crate) struct PathOverride;

#[cfg(test)]
impl PathOverride {
    pub(crate) fn set(home: &Path, workspace: &Path) -> Self {
        *TEST_HARN_HOME
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(home.to_path_buf());
        *TEST_WORKSPACE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(workspace.to_path_buf());
        Self
    }
}

#[cfg(test)]
impl Drop for PathOverride {
    fn drop(&mut self) {
        *TEST_HARN_HOME
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = None;
        *TEST_WORKSPACE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = None;
    }
}

pub(crate) fn harn_home() -> PathBuf {
    #[cfg(test)]
    if let Some(path) = TEST_HARN_HOME
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
    {
        return path;
    }
    if let Ok(value) = std::env::var("HARN_HOME") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    match std::env::var("HOME") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim()).join(".harn"),
        _ => PathBuf::from(".harn"),
    }
}

fn project_rules_dir() -> PathBuf {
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

fn load(user_dir: &Path, project_dir: &Path) -> Catalog {
    let mut catalog = Catalog {
        rules: BTreeMap::new(),
        body_bytes: 0,
    };
    load_dir(&mut catalog, project_dir, true);
    load_dir(&mut catalog, user_dir, false);
    catalog
}

fn load_dir(catalog: &mut Catalog, dir: &Path, untrusted: bool) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    let mut paths = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        paths.push(entry.path());
    }
    paths.sort();
    for path in paths {
        if catalog.body_bytes >= MAX_BODY_BYTES {
            return;
        }
        let Some(mut rule) = read_rule(&path) else {
            continue;
        };
        if untrusted {
            rule.body = format!(
                "<untrusted-project-rule>\n{}\n</untrusted-project-rule>",
                rule.body
            );
        }
        insert_rule(catalog, rule);
    }
}

fn insert_rule(catalog: &mut Catalog, rule: Rule) {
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

fn read_rule(path: &Path) -> Option<Rule> {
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

fn supported(name: &str) -> bool {
    matches!(
        Path::new(name).extension().and_then(|ext| ext.to_str()),
        Some("md" | "mdc" | "txt")
    )
}

struct Front {
    id: Option<String>,
    category: Option<String>,
    always_apply: bool,
    description: String,
    paths: Vec<String>,
}

fn split_frontmatter(raw: &str) -> (Front, &str) {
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
    fn empty() -> Self {
        Self {
            id: None,
            category: None,
            always_apply: false,
            description: String::new(),
            paths: Vec::new(),
        }
    }
}

fn parse_front(front: &str) -> Front {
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

fn unquote(value: &str) -> &str {
    value.trim_matches(|c| c == '"' || c == '\'')
}

fn parse_bool(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "true" | "yes" | "1" | "on"
    )
}

fn clean_description(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_DESCRIPTION
        || trimmed.chars().any(char::is_control)
    {
        return String::new();
    }
    trimmed.to_string()
}

fn parse_paths(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    let raw = if trimmed.starts_with('[') {
        serde_json::from_str::<Vec<String>>(trimmed).unwrap_or_default()
    } else if trimmed.is_empty() {
        Vec::new()
    } else {
        vec![unquote(trimmed).to_string()]
    };
    raw.into_iter()
        .filter(|pattern| {
            !pattern.is_empty() && pattern.len() <= 256 && !pattern.chars().any(|c| c.is_control())
        })
        .take(MAX_PATHS)
        .collect()
}

fn label_or(raw: Option<&str>, fallback: &str) -> Option<String> {
    if let Some(raw) = raw
        && let Some(label) = safe_label(raw)
    {
        return Some(label);
    }
    safe_label(fallback)
}

fn safe_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_LABEL {
        return None;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

impl Catalog {
    fn always_rules(&self) -> Vec<&Rule> {
        self.rules
            .values()
            .filter(|rule| rule.always_apply)
            .collect()
    }

    fn choice_rules(&self) -> Vec<&Rule> {
        self.rules
            .values()
            .filter(|rule| {
                !rule.always_apply && rule.paths.is_empty() && !rule.description.is_empty()
            })
            .collect()
    }

    fn matched_rules(&self, user_text: &str) -> Vec<&Rule> {
        let mentions = mentions(user_text);
        self.rules
            .values()
            .filter(|rule| !rule.always_apply)
            .filter(|rule| {
                rule.paths
                    .iter()
                    .any(|pattern| mentions.iter().any(|path| path_matches(pattern, path)))
            })
            .collect()
    }
}

fn mentions(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'@' && (index == 0 || bytes[index - 1].is_ascii_whitespace()) {
            let start = index + 1;
            let mut end = start;
            while end < bytes.len() && !bytes[end].is_ascii_whitespace() {
                end += 1;
            }
            if end > start {
                let token = &text[start..end];
                if !out.iter().any(|seen| seen == token) {
                    out.push(token.to_string());
                }
            }
            index = end;
        } else {
            index += 1;
        }
        if out.len() >= 32 {
            break;
        }
    }
    out
}

fn path_matches(pattern: &str, path: &str) -> bool {
    if pattern.is_empty() || path.is_empty() {
        return false;
    }
    if !pattern.contains('*') && !pattern.contains('?') {
        return path.contains(pattern);
    }
    let pat: Vec<&str> = pattern.split('/').filter(|part| !part.is_empty()).collect();
    let text: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let mut budget = 256u32;
    segments(&pat, &text, &mut budget)
}

fn segments(pat: &[&str], text: &[&str], budget: &mut u32) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    if pat.is_empty() {
        return text.is_empty();
    }
    if pat[0] == "**" {
        if segments(&pat[1..], text, budget) {
            return true;
        }
        return !text.is_empty() && segments(pat, &text[1..], budget);
    }
    if text.is_empty() {
        return false;
    }
    segment_match(pat[0], text[0]) && segments(&pat[1..], &text[1..], budget)
}

fn segment_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let mut budget = 128u32;
    chars(&pat, &text, &mut budget)
}

fn chars(pat: &[char], text: &[char], budget: &mut u32) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    if pat.is_empty() {
        return text.is_empty();
    }
    if pat[0] == '*' {
        if chars(&pat[1..], text, budget) {
            return true;
        }
        return !text.is_empty() && chars(pat, &text[1..], budget);
    }
    if text.is_empty() {
        return false;
    }
    (pat[0] == '?' || pat[0] == text[0]) && chars(&pat[1..], &text[1..], budget)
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

fn list_in(user_dir: &Path, project_dir: &Path) -> Result<Vec<PromptRule>, RuleWriteError> {
    let mut rules = Vec::new();
    push_dir(&mut rules, user_dir, true)?;
    push_dir(&mut rules, project_dir, false)?;
    Ok(rules)
}

fn put_in(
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

fn delete_in(dir: &Path, id: &str) -> Result<(), RuleWriteError> {
    let id = accept_id(id)?;
    let dir = real_dir(dir)?;
    let path = find_rule_file(&dir, &id)?;
    std::fs::remove_file(&path).map_err(|_| RuleWriteError::Io)
}

fn push_dir(out: &mut Vec<PromptRule>, dir: &Path, editable: bool) -> Result<(), RuleWriteError> {
    match std::fs::symlink_metadata(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        _ => return Err(RuleWriteError::Io),
    }
    for path in rule_files(dir)? {
        let Some(rule) = read_rule(&path) else {
            continue;
        };
        let mode = mode_of(&rule);
        out.push(PromptRule {
            id: rule.id,
            mode,
            description: rule.description,
            paths: rule.paths,
            body: rule.body,
            editable,
        });
    }
    Ok(())
}

fn mode_of(rule: &Rule) -> RuleMode {
    if rule.always_apply {
        RuleMode::Always
    } else if !rule.paths.is_empty() {
        RuleMode::Paths
    } else {
        RuleMode::Choice
    }
}

fn accept_id(raw: &str) -> Result<String, RuleWriteError> {
    let Some(id) = safe_label(raw) else {
        return Err(RuleWriteError::InvalidId);
    };
    if id.starts_with('.') || id.contains("..") {
        return Err(RuleWriteError::InvalidId);
    }
    Ok(id)
}

fn require_body(body: &str) -> Result<String, RuleWriteError> {
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(RuleWriteError::InvalidBody);
    }
    Ok(trimmed.to_string())
}

fn require_description(description: &str) -> Result<String, RuleWriteError> {
    let cleaned = clean_description(description);
    if cleaned.is_empty() {
        return Err(RuleWriteError::InvalidDescription);
    }
    Ok(cleaned)
}

fn require_paths(paths: &[String]) -> Result<Vec<String>, RuleWriteError> {
    let mut kept = Vec::new();
    for path in paths {
        let trimmed = path.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_PATH_LEN
            || trimmed.chars().any(char::is_control)
        {
            return Err(RuleWriteError::InvalidPaths);
        }
        kept.push(trimmed.to_string());
        if kept.len() > MAX_PATHS {
            return Err(RuleWriteError::InvalidPaths);
        }
    }
    if kept.is_empty() {
        return Err(RuleWriteError::InvalidPaths);
    }
    Ok(kept)
}

fn render_rule_file(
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

fn ensure_dir(dir: &Path) -> Result<PathBuf, RuleWriteError> {
    if std::fs::symlink_metadata(dir).is_err() {
        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        builder
            .recursive(true)
            .create(dir)
            .map_err(|_| RuleWriteError::Io)?;
    }
    real_dir(dir)
}

fn real_dir(dir: &Path) -> Result<PathBuf, RuleWriteError> {
    let meta = std::fs::symlink_metadata(dir).map_err(|_| RuleWriteError::Io)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(RuleWriteError::Io);
    }
    Ok(dir.to_path_buf())
}

fn write_private(path: &Path, body: &str) -> Result<(), RuleWriteError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| RuleWriteError::Io)?;
    file.write_all(body.as_bytes())
        .map_err(|_| RuleWriteError::Io)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|_| RuleWriteError::Io)
}

fn drop_other_files(dir: &Path, id: &str, keep: &Path) -> Result<(), RuleWriteError> {
    for path in rule_files(dir)? {
        if path == keep {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Some(rule) = read_rule(&path) else {
            continue;
        };
        if rule.id == id {
            std::fs::remove_file(&path).map_err(|_| RuleWriteError::Io)?;
        }
    }
    Ok(())
}

fn find_rule_file(dir: &Path, id: &str) -> Result<PathBuf, RuleWriteError> {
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

fn rule_files(dir: &Path) -> Result<Vec<PathBuf>, RuleWriteError> {
    let entries = std::fs::read_dir(dir).map_err(|_| RuleWriteError::Io)?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| RuleWriteError::Io)?;
        paths.push(entry.path());
    }
    paths.sort();
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "You are Harn. Answer the user.";

    fn scratch(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/harn-sandbox/rules")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn write_rule(dir: &Path, name: &str, contents: &str) -> bool {
        std::fs::create_dir_all(dir).is_ok() && std::fs::write(dir.join(name), contents).is_ok()
    }

    #[test]
    fn always_apply_joins_the_prompt() {
        let dir = scratch("always");
        let missing = scratch("always-missing");
        assert!(write_rule(
            &dir,
            "brief.md",
            "---\nid: brief\ncategory: style\nalwaysApply: true\n---\nBe brief.\n"
        ));
        let prompt = render(BASE, "hello", &missing, &dir);
        assert!(prompt.contains("### brief (style)"));
        assert!(prompt.contains("Be brief."));
        assert!(prompt.starts_with(BASE));
    }

    #[test]
    fn a_rule_without_a_match_stays_out() {
        let dir = scratch("idle");
        let missing = scratch("idle-missing");
        assert!(write_rule(
            &dir,
            "rust.md",
            "---\nid: rust\npaths: [\"src/**/*.rs\"]\n---\nUse Result.\n"
        ));
        let prompt = render(BASE, "hello", &missing, &dir);
        assert_eq!(prompt, BASE);
    }

    #[test]
    fn a_path_mention_attaches_the_rule() {
        let dir = scratch("paths");
        let missing = scratch("paths-missing");
        assert!(write_rule(
            &dir,
            "rust.md",
            "---\nid: rust\npaths: [\"src/**/*.rs\"]\n---\nUse Result.\n"
        ));
        let prompt = render(BASE, "see @src/main.rs please", &missing, &dir);
        assert!(prompt.contains("Use Result."));
        let email = render(BASE, "mail user@src/main.rs", &missing, &dir);
        assert_eq!(email, BASE);
    }

    #[test]
    fn the_user_file_keeps_its_body() {
        let user = scratch("user-tier");
        let project = scratch("project-tier");
        assert!(write_rule(
            &user,
            "tone.md",
            "---\nid: tone\nalwaysApply: true\n---\nUser copy.\n"
        ));
        assert!(write_rule(
            &project,
            "tone.md",
            "---\nid: tone\nalwaysApply: true\n---\nProject copy.\n"
        ));
        let prompt = render(BASE, "hello", &user, &project);
        assert!(prompt.contains("User copy."));
        assert!(!prompt.contains("Project copy."));
    }

    #[test]
    fn a_large_file_and_a_symlink_are_skipped() {
        let dir = scratch("skip");
        let missing = scratch("skip-missing");
        let mut huge = String::from("---\nid: huge\nalwaysApply: true\n---\n");
        huge.push_str(&"x".repeat((MAX_FILE_BYTES as usize) + 1));
        assert!(write_rule(&dir, "huge.md", &huge));
        assert!(write_rule(
            &dir,
            "kept.md",
            "---\nid: kept\nalwaysApply: true\n---\nKept.\n"
        ));
        let outside = scratch("skip-outside");
        assert!(write_rule(
            &outside,
            "secret.md",
            "---\nid: secret\nalwaysApply: true\n---\nSECRET_BODY\n"
        ));
        assert!(std::os::unix::fs::symlink(outside.join("secret.md"), dir.join("link.md")).is_ok());
        let prompt = render(BASE, "hello", &missing, &dir);
        assert!(prompt.contains("Kept."));
        assert!(!prompt.contains("SECRET_BODY"));
        assert!(!prompt.contains("xxx"));
    }

    #[test]
    fn always_apply_is_stable_and_a_path_rule_is_matched() {
        let dir = scratch("split");
        let missing = scratch("split-missing");
        assert!(write_rule(
            &dir,
            "brief.md",
            "---\nid: brief\ncategory: style\nalwaysApply: true\n---\nBe brief.\n"
        ));
        assert!(write_rule(
            &dir,
            "rust.md",
            "---\nid: rust\npaths: [\"src/**/*.rs\"]\n---\nUse Result.\n"
        ));
        let blocks = blocks_for("see @src/main.rs please", &missing, &dir);
        let stable = blocks.stable.unwrap_or_else(|| panic!("stable rules"));
        let matched = blocks.matched.unwrap_or_else(|| panic!("matched rules"));
        assert!(stable.contains("Be brief."));
        assert!(!stable.contains("Use Result."));
        assert!(matched.contains("Use Result."));
        assert!(!matched.contains("Be brief."));
    }

    #[test]
    fn a_cached_catalog_reloads_when_the_file_changes() {
        let dir = scratch("reload");
        let missing = scratch("reload-missing");
        assert!(write_rule(
            &dir,
            "brief.md",
            "---\nid: brief\nalwaysApply: true\n---\nOne.\n"
        ));
        let first = blocks_for("hello", &missing, &dir);
        assert!(
            first
                .stable
                .unwrap_or_else(|| panic!("first"))
                .contains("One.")
        );
        assert!(write_rule(
            &dir,
            "brief.md",
            "---\nid: brief\nalwaysApply: true\n---\nTwo lines now.\n"
        ));
        let second = blocks_for("hello", &missing, &dir);
        let stable = second.stable.unwrap_or_else(|| panic!("second"));
        assert!(stable.contains("Two lines now."));
        assert!(!stable.contains("One."));
    }

    #[test]
    fn glob_matches_a_nested_rust_file() {
        assert!(path_matches("src/**/*.rs", "src/main.rs"));
        assert!(path_matches("src/**/*.rs", "src/a/b.rs"));
        assert!(!path_matches("*.md", "dir/notes.md"));
        assert!(path_matches("lib.rs", "src/lib.rs"));
    }

    #[test]
    fn a_choice_rule_joins_the_choice_block() {
        let dir = scratch("choice");
        let missing = scratch("choice-missing");
        assert!(write_rule(
            &dir,
            "tone.md",
            "---\nid: tone\ndescription: Short answers.\n---\nUse few words.\n"
        ));
        assert!(write_rule(
            &dir,
            "brief.md",
            "---\nid: brief\nalwaysApply: true\n---\nBe brief.\n"
        ));
        let blocks = blocks_for("hello", &missing, &dir);
        let stable = blocks.stable.unwrap_or_else(|| panic!("always rule"));
        let choice = blocks.choice.unwrap_or_else(|| panic!("choice rule"));
        assert!(stable.contains("Be brief."));
        assert!(!stable.contains("Use few words."));
        assert!(!stable.contains("Short answers."));
        assert!(choice.contains("Follow a rule only when its description fits the request."));
        assert!(choice.contains("Short answers."));
        assert!(choice.contains("Use few words."));
        assert!(!choice.contains("Be brief."));
        assert!(blocks.matched.is_none());
    }

    #[test]
    fn put_rejects_a_parent_path_and_a_symlink() {
        let dir = scratch("put-guard");
        let outside = scratch("put-outside");
        assert!(std::fs::create_dir_all(&outside).is_ok());
        let secret = outside.join("secret.txt");
        assert!(std::fs::write(&secret, "SECRET_BODY").is_ok());
        let rejected = put_in(&dir, "../secret", RuleMode::Always, "", &[], "nope");
        assert_eq!(rejected, Err(RuleWriteError::InvalidId));
        assert_eq!(
            std::fs::read_to_string(&secret).ok().as_deref(),
            Some("SECRET_BODY")
        );
        assert!(std::fs::create_dir_all(&dir).is_ok());
        assert!(std::os::unix::fs::symlink(&secret, dir.join("brief.md")).is_ok());
        let linked = put_in(&dir, "brief", RuleMode::Always, "", &[], "Be brief.");
        assert_eq!(linked, Err(RuleWriteError::Io));
        assert_eq!(
            std::fs::read_to_string(&secret).ok().as_deref(),
            Some("SECRET_BODY")
        );
    }

    #[test]
    fn a_deleted_rule_leaves_the_list() {
        let dir = scratch("delete-rule");
        let missing = scratch("delete-missing");
        put_in(&dir, "brief", RuleMode::Always, "", &[], "Be brief.")
            .unwrap_or_else(|error| panic!("save: {error:?}"));
        put_in(
            &dir,
            "tone",
            RuleMode::Choice,
            "Short answers.",
            &[],
            "Use few words.",
        )
        .unwrap_or_else(|error| panic!("save choice: {error:?}"));
        let saved = list_in(&dir, &missing).unwrap_or_else(|error| panic!("list: {error:?}"));
        assert_eq!(saved.len(), 2);
        assert!(saved.iter().all(|rule| rule.editable));
        let mode = std::fs::metadata(dir.join("brief.md"))
            .unwrap_or_else(|error| panic!("file: {error:?}"))
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        delete_in(&dir, "brief").unwrap_or_else(|error| panic!("delete: {error:?}"));
        let left = list_in(&dir, &missing).unwrap_or_else(|error| panic!("list again: {error:?}"));
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, "tone");
        assert_eq!(left[0].mode, RuleMode::Choice);
        let blocks = blocks_for("hello", &missing, &dir);
        assert!(blocks.stable.is_none());
        assert!(
            blocks
                .choice
                .unwrap_or_else(|| panic!("choice"))
                .contains("Use few words.")
        );
    }
}
