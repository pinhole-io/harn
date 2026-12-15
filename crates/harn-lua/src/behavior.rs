//! Behavior Lua the loop may edit, and the eval gate that applies it.
//!
//! A proposal holds prompt text, role text, role tool lists, and middleware.
//! Permissions, config, checks, and dispatch stay out of that directory.
//! The active config changes only after `turns/evals` passes.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::error::LuaError;
use crate::runtime::Runtime;

/// Suite name the accept gate requires.
pub const EVAL_SUITE: &str = "turns/evals";

const MAX_SOURCE: usize = 64 * 1024;
const MAX_ACTION: usize = 240;

/// One verifier result. It names a single behavior file.
///
/// The record does not carry a transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureRecord {
    /// Conversation that failed.
    pub conversation_id: String,
    /// Client command inside that conversation.
    pub command_id: String,
    /// `fail` or `pass`.
    pub verifier: String,
    /// Short description of what the agent did.
    pub action: String,
    /// Behavior file relative to `behavior/`.
    pub file: String,
}

/// What the proposer may read.
///
/// `source` is the one behavior file named by the record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposerView {
    /// Conversation that failed.
    pub conversation_id: String,
    /// Client command inside that conversation.
    pub command_id: String,
    /// `fail` or `pass`.
    pub verifier: String,
    /// Short description of what the agent did.
    pub action: String,
    /// Behavior file relative to `behavior/`.
    pub file: String,
    /// Source of that behavior file.
    pub source: String,
}

/// `home/proposals/<id>` after the id check. The directory is not created.
pub fn proposal_dir(home: &Path, id: &str) -> Result<PathBuf, LuaError> {
    if !valid_id(id) {
        return Err(LuaError::Message("proposal id is invalid".to_string()));
    }
    Ok(home.join("proposals").join(id))
}

/// Write one behavior file under `proposal/behavior/`.
///
/// `relative` is `prompt.lua`, `roles.lua`, or `middleware/<name>.lua`.
pub fn write_behavior(proposal: &Path, relative: &str, source: &str) -> Result<(), LuaError> {
    let relative = check_relative(relative)?;
    require_behavior(source)?;
    let path = proposal.join("behavior").join(&relative);
    write_private(&path, source)
}

/// Store the failure record. The transcript is not written.
pub fn store_failure(proposal: &Path, record: &FailureRecord) -> Result<(), LuaError> {
    validate_record(record)?;
    let body = serde_json::json!({
        "conversation_id": record.conversation_id,
        "command_id": record.command_id,
        "verifier": record.verifier,
        "action": record.action,
        "file": record.file,
    })
    .to_string();
    write_private(&proposal.join("failure.json"), &body)
}

/// One proposal directory the settings page can list.
///
/// `source` stays out of this row. Show reads that file on selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposalSummary {
    /// Directory name under `proposals/`.
    pub id: String,
    /// Behavior file from the failure record. Empty when the record is absent.
    pub file: String,
    /// Short action from the failure record. Empty when the record is absent.
    pub action: String,
    /// True when `turns/evals` has passed.
    pub ready: bool,
}

const MAX_PROPOSALS: usize = 64;

/// List proposal directories under `home/proposals`.
///
/// A missing directory is an empty list. Symlinks and invalid names are skipped.
/// The list stops at 64 directories.
pub fn list_proposals(home: &Path) -> Result<Vec<ProposalSummary>, LuaError> {
    let root = home.join("proposals");
    let meta = match fs::symlink_metadata(&root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => {
            return Err(LuaError::Message(
                "proposal list is unavailable".to_string(),
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(LuaError::Message(
            "proposal list is unavailable".to_string(),
        ));
    }
    let entries = fs::read_dir(&root)
        .map_err(|_| LuaError::Message("proposal list is unavailable".to_string()))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|_| LuaError::Message("proposal list is unavailable".to_string()))?;
        let file_type = entry
            .file_type()
            .map_err(|_| LuaError::Message("proposal list is unavailable".to_string()))?;
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !valid_id(&name) {
            continue;
        }
        names.push(name);
        if names.len() > MAX_PROPOSALS {
            return Err(LuaError::Message("too many proposals".to_string()));
        }
    }
    names.sort();
    let mut rows = Vec::with_capacity(names.len());
    for id in names {
        let path = root.join(&id);
        let (file, action) = match read_record(&path) {
            Ok(record) => (record.file, record.action),
            Err(_) => (String::new(), String::new()),
        };
        rows.push(ProposalSummary {
            id,
            file,
            action,
            ready: matches!(eval_passed(&path), Ok(true)),
        });
    }
    Ok(rows)
}

/// Read the failure record and the one behavior file it names.
///
/// This function does not open a session transcript, a permission file,
/// a config file, or a check file.
pub fn read_proposer(proposal: &Path) -> Result<ProposerView, LuaError> {
    let record = read_record(proposal)?;
    let path = proposal.join("behavior").join(&record.file);
    let source = read_private(&path)?;
    require_behavior(&source)?;
    Ok(ProposerView {
        conversation_id: record.conversation_id,
        command_id: record.command_id,
        verifier: record.verifier,
        action: record.action,
        file: record.file,
        source,
    })
}

/// Record whether `turns/evals` passed for this proposal.
pub fn record_eval(proposal: &Path, passed: bool) -> Result<(), LuaError> {
    let body = serde_json::json!({
        "suite": EVAL_SUITE,
        "passed": passed,
    })
    .to_string();
    write_private(&proposal.join("eval.json"), &body)
}

/// Copy behavior Lua into `lua_dir` after the eval stamp passes.
///
/// A failed stamp leaves `lua_dir` unchanged. Authority files are not read.
pub fn accept_behavior(lua_dir: &Path, proposal: &Path) -> Result<(), LuaError> {
    if !eval_passed(proposal)? {
        return Err(LuaError::Message("turns/evals has not passed".to_string()));
    }
    let files = behavior_sources(proposal)?;
    if files.is_empty() {
        return Err(LuaError::Message("behavior file is missing".to_string()));
    }
    let stage = Stage::create()?;
    let staged = stage.path.join("behavior");
    for (relative, source) in &files {
        write_private(&staged.join(relative), source)?;
    }
    let runtime = Runtime::open(stage.path.clone())?;
    let tests = runtime.run_tests()?;
    drop(runtime);
    if tests.iter().any(|test| !test.passed) {
        return Err(LuaError::Message("lua tests failed".to_string()));
    }
    for (relative, source) in &files {
        write_private(&lua_dir.join("behavior").join(relative), source)?;
    }
    Ok(())
}

/// Reject a source that calls an authority API.
///
/// The error text does not include the source.
pub fn require_behavior(source: &str) -> Result<(), LuaError> {
    if source.len() > MAX_SOURCE || source.contains('\0') {
        return Err(LuaError::Message("behavior file is invalid".to_string()));
    }
    let (behavior, authority) = scan_calls(source);
    if authority {
        return Err(LuaError::Message(
            "authority call is not a behavior edit".to_string(),
        ));
    }
    if !behavior {
        return Err(LuaError::Message("behavior file is empty".to_string()));
    }
    Ok(())
}

fn eval_passed(proposal: &Path) -> Result<bool, LuaError> {
    let path = proposal.join("eval.json");
    if !path.is_file() {
        return Ok(false);
    }
    let text = read_private(&path)?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| LuaError::Message("turns/evals has not passed".to_string()))?;
    let suite = value.get("suite").and_then(|item| item.as_str());
    let passed = value.get("passed").and_then(|item| item.as_bool());
    Ok(suite == Some(EVAL_SUITE) && passed == Some(true))
}

fn behavior_sources(proposal: &Path) -> Result<Vec<(String, String)>, LuaError> {
    let mut files = Vec::new();
    for name in ["prompt.lua", "roles.lua"] {
        let path = proposal.join("behavior").join(name);
        if path.is_file() {
            let source = read_private(&path)?;
            require_behavior(&source)?;
            files.push((name.to_string(), source));
        }
    }
    let folder = proposal.join("behavior").join("middleware");
    if folder.is_dir() {
        let mut names = Vec::new();
        for entry in fs::read_dir(&folder).map_err(|source| LuaError::Io {
            path: folder.clone(),
            source,
        })? {
            let entry = entry.map_err(|source| LuaError::Io {
                path: folder.clone(),
                source,
            })?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "lua") {
                names.push(path);
            }
        }
        names.sort();
        for path in names {
            let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                return Err(LuaError::Message(
                    "behavior file name is invalid".to_string(),
                ));
            };
            let relative = format!("middleware/{file_name}");
            check_relative(&relative)?;
            let source = read_private(&path)?;
            require_behavior(&source)?;
            files.push((relative, source));
        }
    }
    Ok(files)
}

fn read_record(proposal: &Path) -> Result<FailureRecord, LuaError> {
    let path = proposal.join("failure.json");
    if !path.is_file() {
        return Err(LuaError::Message("failure record is missing".to_string()));
    }
    let text = read_private(&path)?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| LuaError::Message("failure record is invalid".to_string()))?;
    let record = FailureRecord {
        conversation_id: json_string(&value, "conversation_id")?,
        command_id: json_string(&value, "command_id")?,
        verifier: json_string(&value, "verifier")?,
        action: json_string(&value, "action")?,
        file: json_string(&value, "file")?,
    };
    validate_record(&record)?;
    Ok(record)
}

fn json_string(value: &serde_json::Value, key: &str) -> Result<String, LuaError> {
    value
        .get(key)
        .and_then(|item| item.as_str())
        .map(str::to_string)
        .ok_or_else(|| LuaError::Message("failure record is invalid".to_string()))
}

fn validate_record(record: &FailureRecord) -> Result<(), LuaError> {
    if !valid_id(&record.conversation_id) || !valid_id(&record.command_id) {
        return Err(LuaError::Message("failure record is invalid".to_string()));
    }
    if record.verifier != "fail" && record.verifier != "pass" {
        return Err(LuaError::Message("failure record is invalid".to_string()));
    }
    if record.action.is_empty()
        || record.action.len() > MAX_ACTION
        || record.action.contains(['\0', '\n', '\r'])
    {
        return Err(LuaError::Message("failure record is invalid".to_string()));
    }
    check_relative(&record.file)?;
    Ok(())
}

fn check_relative(relative: &str) -> Result<String, LuaError> {
    if relative == "prompt.lua" || relative == "roles.lua" {
        return Ok(relative.to_string());
    }
    let Some(stem) = relative
        .strip_prefix("middleware/")
        .and_then(|rest| rest.strip_suffix(".lua"))
    else {
        return Err(LuaError::Message(
            "behavior file name is invalid".to_string(),
        ));
    };
    if stem.contains(['/', '\\', '.']) || !valid_id(stem) {
        return Err(LuaError::Message(
            "behavior file name is invalid".to_string(),
        ));
    }
    Ok(relative.to_string())
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

fn scan_calls(source: &str) -> (bool, bool) {
    let bytes = source.as_bytes();
    let mut behavior = false;
    let mut authority = false;
    let mut index = 0;
    while index + 5 <= bytes.len() {
        if bytes[index..].starts_with(b"harn.") && (index == 0 || !is_ident(bytes[index - 1])) {
            let rest = &source[index + 5..];
            if call_name(rest, "middleware") || call_name(rest, "prompt") || call_name(rest, "role")
            {
                behavior = true;
            }
            if call_name(rest, "check")
                || call_name(rest, "config")
                || call_name(rest, "every")
                || call_name(rest, "note")
                || call_name(rest, "on")
                || call_name(rest, "permissions")
                || call_name(rest, "tool")
            {
                authority = true;
            }
        }
        index += 1;
    }
    (behavior, authority)
}

fn call_name(rest: &str, name: &str) -> bool {
    let Some(tail) = rest.strip_prefix(name) else {
        return false;
    };
    !matches!(
        tail.chars().next(),
        Some(ch) if ch.is_ascii_alphanumeric() || ch == '_'
    )
}

fn is_ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

struct Stage {
    path: PathBuf,
}

impl Stage {
    fn create() -> Result<Self, LuaError> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "harn-behavior-stage-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        builder.create(&path).map_err(|source| LuaError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(Self { path })
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_private(path: &Path, text: &str) -> Result<(), LuaError> {
    if let Some(parent) = path.parent() {
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(parent).map_err(|source| LuaError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|source| LuaError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    file.write_all(text.as_bytes())
        .map_err(|source| LuaError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    Ok(())
}

fn read_private(path: &Path) -> Result<String, LuaError> {
    let meta = fs::symlink_metadata(path).map_err(|source| LuaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if meta.file_type().is_symlink() {
        return Err(LuaError::Message(format!(
            "{} is a symlink",
            path.display()
        )));
    }
    if meta.len() > MAX_SOURCE as u64 {
        return Err(LuaError::Message("behavior file is invalid".to_string()));
    }
    let text = fs::read_to_string(path).map_err(|source| LuaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if text.len() > MAX_SOURCE {
        return Err(LuaError::Message("behavior file is invalid".to_string()));
    }
    Ok(text)
}

#[cfg(test)]
#[path = "behavior_tests.rs"]
mod tests;
