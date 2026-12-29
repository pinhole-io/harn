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

mod dir;
mod path_segment;
mod rule_front;

#[cfg(test)]
use path_segment::path_matches;
pub(crate) use rule_front::workspace_root;
#[cfg(test)]
use rule_front::{delete_in, list_in, put_in};
pub use rule_front::{delete_prompt_rule, list_prompt_rules, put_prompt_rule};
use rule_front::{load, project_rules_dir, supported};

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

#[cfg(test)]
mod tests;
