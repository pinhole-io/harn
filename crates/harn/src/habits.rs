//! Review user lines from every agent log and store a proposal.
//!
//! A skill proposal can be copied into each user skill directory.
//! A behavior proposal stays on the Harn accept path.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::behavior;

#[path = "habits_review.rs"]
mod turn;

pub use turn::{review, review_blocking};

const MAX_LINES: usize = 40;
const MAX_TEXT: usize = 16 * 1024;
const MAX_QUOTE: usize = 240;
const MAX_BODY: usize = 64 * 1024;
const MAX_DESCRIPTION: usize = 512;
const UNAVAILABLE: &str = "habits review is not available";

const AUTOMATION: &str = r#"-- @mancer managed
mancer.every("daily 08:00", {
  name = "habits",
  catch_up = "skip",
  overlap = "skip",
  rate = "24h",
}, function(ctx)
  ctx:habits()
end)
"#;

/// One user line the review may show the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserLine {
    /// Agent directory name.
    pub agent: String,
    /// Thread id.
    pub thread: String,
    /// Sequence in that thread log.
    pub seq: u64,
    /// Visible user text.
    pub text: String,
}

/// Highest log sequence already reviewed for each thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Watermark {
    files: BTreeMap<String, u64>,
}

/// `$MANCER_CONFIG`, or `~/.mancer`.
pub fn mancer_config_dir() -> PathBuf {
    std::env::var_os("MANCER_CONFIG")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".mancer"))
}

/// Read new user lines under `config/logs`.
///
/// Tool lines, thinking lines, and lines at or below the watermark stay out.
/// The sample stops at 40 lines or 16 KiB of text.
pub fn sample_user_lines(
    config: &Path,
    mark: &Watermark,
) -> Result<(Vec<UserLine>, Watermark), String> {
    let root = config.join("logs");
    let meta = match fs::symlink_metadata(&root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), mark.clone()));
        }
        Err(_) => return Err("habits log is unavailable".to_string()),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("habits log is unavailable".to_string());
    }
    let mut names = Vec::new();
    for entry in read_dir(&root)? {
        let file_type = entry
            .file_type()
            .map_err(|_| "habits log is unavailable".to_string())?;
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        let Ok(agent) = entry.file_name().into_string() else {
            continue;
        };
        if !valid_agent(&agent) {
            continue;
        }
        names.push(agent);
    }
    names.sort();
    let mut lines = Vec::new();
    let mut next = mark.clone();
    let mut bytes = 0_usize;
    for agent in names {
        let mut threads = Vec::new();
        for entry in read_dir(&root.join(&agent))? {
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|_| "habits log is unavailable".to_string())?;
            if file_type.is_symlink() || !file_type.is_file() {
                continue;
            }
            let Some(thread) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl")
                || !valid_thread(thread)
            {
                continue;
            }
            threads.push((thread.to_string(), path));
        }
        threads.sort();
        for (thread, path) in threads {
            let key = format!("{agent}/{thread}");
            let seen = mark.files.get(&key).copied().unwrap_or(0);
            let mut advanced = seen;
            for record in read_log(&path)? {
                if record.seq <= seen {
                    continue;
                }
                if record.kind != "user" || record.text.is_empty() {
                    advanced = record.seq;
                    continue;
                }
                let text = clip_chars(&record.text, 500);
                let next_bytes = bytes.saturating_add(text.len());
                if lines.len() >= MAX_LINES || next_bytes > MAX_TEXT {
                    next.files.insert(key.clone(), advanced);
                    return Ok((lines, next));
                }
                bytes = next_bytes;
                advanced = record.seq;
                lines.push(UserLine {
                    agent: agent.clone(),
                    thread: thread.clone(),
                    seq: record.seq,
                    text,
                });
            }
            next.files.insert(key, advanced);
        }
    }
    Ok((lines, next))
}

/// Load the watermark. A missing file is an empty mark.
pub fn load_watermark(config: &Path) -> Result<Watermark, String> {
    let path = watermark_path(config);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Watermark::default());
        }
        Err(_) => return Err("habits watermark is unavailable".to_string()),
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_BODY as u64 {
        return Err("habits watermark is unavailable".to_string());
    }
    let text =
        fs::read_to_string(&path).map_err(|_| "habits watermark is unavailable".to_string())?;
    let value: Value =
        serde_json::from_str(&text).map_err(|_| "habits watermark is unavailable".to_string())?;
    let mut files = BTreeMap::new();
    let Some(map) = value.get("files").and_then(|item| item.as_object()) else {
        return Err("habits watermark is unavailable".to_string());
    };
    for (key, seq) in map {
        let Some(seq) = seq.as_u64() else {
            return Err("habits watermark is unavailable".to_string());
        };
        if !valid_mark_key(key) {
            return Err("habits watermark is unavailable".to_string());
        }
        files.insert(key.clone(), seq);
    }
    Ok(Watermark { files })
}

/// Store the watermark after a review finishes.
pub fn store_watermark(config: &Path, mark: &Watermark) -> Result<(), String> {
    let body = json!({ "files": mark.files }).to_string();
    write_private(&watermark_path(config), &body)
}

/// Write one skill proposal and its evidence file.
pub fn store_skill(
    home: &Path,
    id: &str,
    description: &str,
    body: &str,
    evidence: &Evidence,
) -> Result<(), String> {
    if !valid_skill_id(id) || !valid_description(description) || !valid_body(body) {
        return Err("skill text is invalid".to_string());
    }
    let proposal = behavior::proposal_dir(home, id).map_err(|error| error.to_string())?;
    let rendered = format!("---\ndescription: {description}\n---\n{body}\n");
    if rendered.len() > MAX_BODY {
        return Err("skill text is invalid".to_string());
    }
    write_private(&proposal.join("skill").join("SKILL.md"), &rendered)?;
    write_evidence(&proposal, evidence)
}

/// Write one behavior file. An authority call is rejected.
pub fn store_behavior(home: &Path, id: &str, file: &str, source: &str) -> Result<(), String> {
    let proposal = behavior::proposal_dir(home, id).map_err(|error| error.to_string())?;
    behavior::write_behavior(&proposal, file, source).map_err(|error| error.to_string())
}

/// One short quote that explains a proposal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    /// Agent that produced the line.
    pub agent: String,
    /// Thread that produced the line.
    pub thread: String,
    /// At most 240 characters.
    pub quote: String,
}

/// Copy `SKILL.md` into each user skill directory.
///
/// A symlink target is refused. This function does not copy Lua.
pub fn accept_skill(proposal: &Path, targets: &[PathBuf]) -> Result<(), String> {
    let source = proposal.join("skill").join("SKILL.md");
    let text = read_private(&source)?;
    if text.len() > MAX_BODY || text.contains('\0') {
        return Err("skill text is invalid".to_string());
    }
    let id = proposal
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| valid_skill_id(name))
        .ok_or_else(|| "skill text is invalid".to_string())?;
    for target in targets {
        if path_is_symlink(target) {
            return Err("skill target is a symlink".to_string());
        }
        let dest_dir = target.join(id);
        if path_is_symlink(&dest_dir) {
            return Err("skill target is a symlink".to_string());
        }
    }
    for target in targets {
        let dest_dir = target.join(id);
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(&dest_dir)
            .map_err(|_| "skill target is unavailable".to_string())?;
        if path_is_symlink(&dest_dir) {
            return Err("skill target is a symlink".to_string());
        }
        write_private(&dest_dir.join("SKILL.md"), &text)?;
    }
    Ok(())
}

/// The four user skill directories.
pub fn skill_targets(harn_home: &Path, user_home: &Path) -> [PathBuf; 4] {
    [
        harn_home.join("skills"),
        user_home.join(".cursor").join("skills"),
        user_home.join(".claude").join("skills"),
        user_home.join(".codex").join("skills"),
    ]
}

/// Write the daily automation. The file does not start a coding session.
pub fn enable_daily(config: &Path) -> Result<(), String> {
    write_private(&automation_path(config), AUTOMATION)
}

/// Remove the daily automation when it is the habits file.
pub fn disable_daily(config: &Path) -> Result<(), String> {
    let path = automation_path(config);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("habits automation is unavailable".to_string()),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("habits automation is unavailable".to_string());
    }
    let text =
        fs::read_to_string(&path).map_err(|_| "habits automation is unavailable".to_string())?;
    if !text.contains("ctx:habits()") {
        return Err("habits automation is not the daily review".to_string());
    }
    fs::remove_file(&path).map_err(|_| "habits automation is unavailable".to_string())
}

struct LogRow {
    seq: u64,
    kind: String,
    text: String,
}

fn write_evidence(proposal: &Path, evidence: &Evidence) -> Result<(), String> {
    let body = json!({
        "agent": evidence.agent,
        "thread": evidence.thread,
        "quote": evidence.quote,
    })
    .to_string();
    write_private(&proposal.join("evidence.json"), &body)
}

fn read_log(path: &Path) -> Result<Vec<LogRow>, String> {
    let meta = fs::symlink_metadata(path).map_err(|_| "habits log is unavailable".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 32 * 1024 * 1024 {
        return Err("habits log is unavailable".to_string());
    }
    let text = fs::read_to_string(path).map_err(|_| "habits log is unavailable".to_string())?;
    let mut rows = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(seq) = value.get("seq").and_then(|item| item.as_u64()) else {
            continue;
        };
        let kind = value
            .get("kind")
            .and_then(|item| item.as_str())
            .unwrap_or("")
            .to_string();
        let text = value
            .get("text")
            .and_then(|item| item.as_str())
            .unwrap_or("")
            .to_string();
        rows.push(LogRow { seq, kind, text });
    }
    Ok(rows)
}

fn read_dir(path: &Path) -> Result<Vec<fs::DirEntry>, String> {
    let entries = fs::read_dir(path).map_err(|_| "habits log is unavailable".to_string())?;
    entries
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "habits log is unavailable".to_string())
}

fn watermark_path(config: &Path) -> PathBuf {
    config.join("habits").join("watermark.json")
}

fn automation_path(config: &Path) -> PathBuf {
    config.join("automations").join("habits.lua")
}

fn field_str<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(|item| item.as_str()).unwrap_or("")
}

fn clip_quote(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
        .filter(|ch| *ch != '\0')
        .collect();
    clip_chars(flat.trim(), MAX_QUOTE)
}

fn clip_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn valid_description(text: &str) -> bool {
    text.len() <= MAX_DESCRIPTION && !text.contains(['\0', '\n', '\r'])
}

fn valid_body(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_BODY && !text.contains('\0')
}

fn valid_skill_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    let Some((first, rest)) = bytes.split_first() else {
        return false;
    };
    if bytes.len() > 64 || !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    let Some((last, middle)) = rest.split_last() else {
        return true;
    };
    (last.is_ascii_lowercase() || last.is_ascii_digit())
        && middle
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

fn valid_agent(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

fn valid_thread(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && !id.contains(['/', '\\', '\0', '\n', '\r'])
        && id != "."
        && id != ".."
        && !id.contains("..")
}

fn valid_mark_key(key: &str) -> bool {
    let Some((agent, thread)) = key.split_once('/') else {
        return false;
    };
    valid_agent(agent) && valid_thread(thread) && !key[agent.len() + 1..].contains('/')
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn path_is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

fn read_private(path: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(path).map_err(|_| "skill file is missing".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_BODY as u64 {
        return Err("skill file is missing".to_string());
    }
    fs::read_to_string(path).map_err(|_| "skill file is missing".to_string())
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(parent)
            .map_err(|_| "habits file is unavailable".to_string())?;
        if path_is_symlink(parent) {
            return Err("habits file is unavailable".to_string());
        }
    }
    if path_is_symlink(path) {
        return Err("habits file is unavailable".to_string());
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| "habits file is unavailable".to_string())?;
    file.write_all(text.as_bytes())
        .map_err(|_| "habits file is unavailable".to_string())?;
    Ok(())
}

#[cfg(test)]
#[path = "habits_tests.rs"]
mod tests;
