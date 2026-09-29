//! Markdown rules that join the system prompt.
//!
//! Files live in `~/.harn/rules` and `<workspace>/.harn/rules`.
//! `HARN_HOME` replaces `~/.harn`. `HARN_RULES_DIR` replaces the user rules directory.
//! A project file with the same id replaces the user file.
//!
//! `alwaysApply: true` is always attached. A `paths` glob is attached when
//! the user text contains an `@path` that matches. Other rules stay out.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAX_FILE_BYTES: u64 = 64 * 1024;
const MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_PATHS: usize = 32;
const MAX_LABEL: usize = 64;

struct Rule {
    id: String,
    category: String,
    always_apply: bool,
    paths: Vec<String>,
    body: String,
}

struct Catalog {
    rules: BTreeMap<String, Rule>,
    body_bytes: usize,
}

/// Render the rules that apply to one user turn.
pub(crate) fn active_rules(user_text: &str) -> Option<String> {
    let catalog = load(&user_rules_dir(), &project_rules_dir());
    render_rules(&catalog, user_text)
}

#[cfg(test)]
fn render(base: &str, user_text: &str, user_dir: &Path, project_dir: &Path) -> String {
    let catalog = load(user_dir, project_dir);
    let Some(rules) = render_rules(&catalog, user_text) else {
        return base.to_string();
    };
    format!("{base}\n\n{rules}")
}

fn render_rules(catalog: &Catalog, user_text: &str) -> Option<String> {
    let chosen = catalog.choose(user_text);
    if chosen.is_empty() {
        return None;
    }
    tracing::debug!(rules = chosen.len(), "prompt rules");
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

fn user_rules_dir() -> PathBuf {
    if let Ok(value) = std::env::var("HARN_RULES_DIR") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    harn_home().join("rules")
}

pub(crate) fn harn_home() -> PathBuf {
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
    load_dir(&mut catalog, user_dir);
    load_dir(&mut catalog, project_dir);
    catalog
}

fn load_dir(catalog: &mut Catalog, dir: &Path) {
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
        let Some(rule) = read_rule(&path) else {
            continue;
        };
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
    fn choose(&self, user_text: &str) -> Vec<&Rule> {
        let mentions = mentions(user_text);
        let mut out = Vec::new();
        for rule in self.rules.values() {
            if rule.always_apply {
                out.push(rule);
            }
        }
        for rule in self.rules.values() {
            if rule.always_apply {
                continue;
            }
            if rule
                .paths
                .iter()
                .any(|pattern| mentions.iter().any(|path| path_matches(pattern, path)))
            {
                out.push(rule);
            }
        }
        out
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
    fn the_project_file_replaces_the_user_file() {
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
        assert!(prompt.contains("Project copy."));
        assert!(!prompt.contains("User copy."));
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
    fn glob_matches_a_nested_rust_file() {
        assert!(path_matches("src/**/*.rs", "src/main.rs"));
        assert!(path_matches("src/**/*.rs", "src/a/b.rs"));
        assert!(!path_matches("*.md", "dir/notes.md"));
        assert!(path_matches("lib.rs", "src/lib.rs"));
    }
}
