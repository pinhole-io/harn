//! Capability checks for model-triggered tools.
//!
//! Approval is a defense-in-depth layer. It never replaces path containment,
//! Bubblewrap, or the destructive-command check.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::plugins::user_input::{
    ApprovalDecision, ApprovalScope, InputAnswer, InputBroker, InputQuestion,
};

mod private;
mod types;

use private::{matches_pattern, normalize_path};
use types::ProjectStore;

const MAX_APPROVAL_FILE_BYTES: u64 = 64 * 1024;
const MAX_PROJECT_RULES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PolicyDecision {
    Allow,
    Ask,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rule {
    pub(crate) tool: String,
    pub(crate) resource: String,
    pub(crate) decision: PolicyDecision,
}

#[derive(Clone)]
pub(crate) struct ApprovalPolicy {
    rules: Arc<Vec<Rule>>,
    project: Arc<ProjectStore>,
    safe_defaults: bool,
    skip_approvals: bool,
    lua: Arc<std::sync::RwLock<harn_lua::Permissions>>,
    lua_dir: Option<PathBuf>,
}

impl ApprovalPolicy {
    #[cfg(test)]
    pub(crate) fn safe(workspace: &Path) -> Self {
        Self::with_rules(workspace, Vec::new())
    }

    pub(crate) fn with_rules(workspace: &Path, rules: Vec<Rule>) -> Self {
        let workspace = workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_path_buf())
            .to_string_lossy()
            .into_owned();
        Self {
            project: Arc::new(ProjectStore::new(&workspace)),
            rules: Arc::new(rules),
            safe_defaults: true,
            skip_approvals: false,
            lua: Arc::new(std::sync::RwLock::new(harn_lua::Permissions::default())),
            lua_dir: None,
        }
    }

    /// Use Lua rules beside the TOML rules. A later reload replaces the lock contents.
    pub(crate) fn with_lua(
        mut self,
        permissions: Arc<std::sync::RwLock<harn_lua::Permissions>>,
        lua_dir: Option<PathBuf>,
    ) -> Self {
        self.lua = permissions;
        self.lua_dir = lua_dir;
        self
    }

    /// Allow every tool call. Rules, saved decisions, and prompts are ignored.
    pub(crate) fn skipping_approvals(mut self) -> Self {
        self.skip_approvals = true;
        self
    }

    /// Whether the global skip setting is active for tools that allow it.
    pub(crate) fn skips_approvals(&self) -> bool {
        self.skip_approvals
    }

    fn lua_verdict(
        &self,
        tool: &str,
        arguments: &serde_json::Value,
        resource: &str,
    ) -> harn_lua::Verdict {
        let permissions = match self.lua.read() {
            Ok(permissions) => permissions.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        if !permissions.active() {
            return harn_lua::Verdict::None;
        }
        let command = command_text(tool, arguments, resource);
        let paths = lua_paths(tool, resource);
        let project = PathBuf::from(&self.project.workspace);
        permissions.verdict(&harn_lua::Query {
            tool,
            command: command.as_deref(),
            paths: &paths,
            project: &project,
            config_dir: self.lua_dir.as_deref(),
            resource,
        })
    }

    #[cfg(test)]
    pub(crate) fn allow_all(workspace: &Path) -> Self {
        let mut policy = Self::safe(workspace);
        policy.safe_defaults = false;
        policy
    }

    pub(crate) fn gate(&self, input: Arc<InputBroker>, interactive: bool) -> ApprovalGate {
        self.gate_with_mode(input, interactive, Arc::new(AtomicBool::new(false)))
    }

    /// `trusted` is shared by the interactive gate and the unattended gate.
    pub(crate) fn gate_with_mode(
        &self,
        input: Arc<InputBroker>,
        interactive: bool,
        trusted: Arc<AtomicBool>,
    ) -> ApprovalGate {
        ApprovalGate {
            policy: self.clone(),
            input,
            interactive,
            session: Arc::new(Mutex::new(HashMap::new())),
            trusted,
            observers: Vec::new(),
        }
    }
}

pub(crate) struct ApprovalGate {
    policy: ApprovalPolicy,
    input: Arc<InputBroker>,
    interactive: bool,
    session: Arc<Mutex<HashMap<Capability, PolicyDecision>>>,
    /// `trusted` session mode. `client://`, `mcp://`, credentials, and destructive commands stay asked.
    trusted: Arc<AtomicBool>,
    observers: Vec<Arc<dyn crate::turns::TurnPlugin>>,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct Capability {
    tool: String,
    resource: String,
}

impl ApprovalGate {
    /// Plugins that receive approval, denial, and unanswered notices.
    #[must_use]
    pub(crate) fn observing(mut self, plugins: Vec<Arc<dyn crate::turns::TurnPlugin>>) -> Self {
        self.observers = plugins;
        self
    }

    async fn emit_tool_approval(
        &self,
        tool: &str,
        resources: &[String],
        decision: ApprovalDecision,
        scope: ApprovalScope,
    ) {
        if self.observers.is_empty() {
            return;
        }
        let event = crate::turns::plugin::InteractionEvent::ToolApproval {
            tool: tool.to_string(),
            resources: resources.to_vec(),
            decision,
            scope,
        };
        crate::turns::plugin::notify_interaction(&self.observers, &event).await;
    }

    async fn emit_unanswered(&self, kind: &str) {
        if self.observers.is_empty() {
            return;
        }
        let event = crate::turns::plugin::InteractionEvent::QuestionUnanswered {
            kind: kind.to_string(),
        };
        crate::turns::plugin::notify_interaction(&self.observers, &event).await;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalFailure {
    Denied(&'static str),
    InvalidInput(String),
}

fn command_text(tool: &str, arguments: &serde_json::Value, resource: &str) -> Option<String> {
    if let Some(command) = resource.strip_prefix("command://") {
        return Some(command.to_string());
    }
    if matches!(tool, "shell" | "process_start" | "process_restart") {
        return arguments
            .get("command")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
    }
    None
}

fn lua_paths(tool: &str, resource: &str) -> Vec<PathBuf> {
    if matches!(
        tool,
        "read" | "ls" | "grep" | "write" | "apply_patch" | "delete"
    ) && !resource.contains("://")
    {
        vec![PathBuf::from(resource)]
    } else {
        Vec::new()
    }
}

fn default_decision(tool: &str) -> PolicyDecision {
    match tool {
        "read" | "ls" | "grep" | "process_list" | "process_status" | "ask_user" | "plan" => {
            PolicyDecision::Allow
        }
        _ => PolicyDecision::Ask,
    }
}

fn safe_resource(tool: &str, resource: &str) -> String {
    if matches!(tool, "shell" | "process_start" | "process_restart")
        || resource.starts_with("command://")
    {
        return "command://redacted".to_string();
    }
    bounded(resource)
}

fn approval_detail(tool: &str) -> String {
    match tool {
        "fetch" => "This tool can send an HTTP request.".to_string(),
        "shell" | "process_start" | "process_restart" => {
            "This tool can execute a command.".to_string()
        }
        "write" | "apply_patch" | "delete" => "This tool can change workspace files.".to_string(),
        "plan" => {
            "This tool can create, update, and delete saved implementation plans.".to_string()
        }
        "skill" => "This tool can create, update, and delete skill files.".to_string(),
        _ => "This tool is not in the default read-only set.".to_string(),
    }
}

fn resources_for(
    tool: &str,
    arguments: &serde_json::Value,
    projected_resource: Option<&str>,
) -> Result<Vec<String>, ApprovalFailure> {
    if tool == "apply_patch" {
        return patch_resources(arguments);
    }
    if let Some(resource) = projected_resource {
        return Ok(vec![bounded(resource)]);
    }
    Ok(vec![resource(tool, arguments)])
}

fn patch_resources(arguments: &serde_json::Value) -> Result<Vec<String>, ApprovalFailure> {
    let patch = arguments
        .get("patch")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            ApprovalFailure::InvalidInput("invalid patch: missing 'patch' string".to_string())
        })?;
    let paths =
        crate::plugins::tools_core::header_paths(patch).map_err(ApprovalFailure::InvalidInput)?;
    if paths.is_empty() {
        return Err(ApprovalFailure::InvalidInput(
            "invalid patch: no file operations".to_string(),
        ));
    }
    Ok(paths
        .into_iter()
        .map(|path| bounded(&normalize_path(&path)))
        .collect())
}

fn resource(tool: &str, arguments: &serde_json::Value) -> String {
    if let Some(path) = arguments.get("path").and_then(serde_json::Value::as_str) {
        return bounded(&normalize_path(path));
    }
    if tool == "fetch"
        && let Some(url) = arguments.get("url").and_then(serde_json::Value::as_str)
        && let Ok(mut parsed) = reqwest::Url::parse(url)
    {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.set_fragment(None);
        return bounded(parsed.as_str());
    }
    if matches!(tool, "shell" | "process_start" | "process_restart") {
        let command = arguments
            .get("command")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        return bounded(&format!("command://{command}"));
    }
    if tool == "process_stop" {
        let id = arguments
            .get("id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        return bounded(&format!("process://{id}"));
    }
    "tool://default".to_string()
}

fn bounded(value: &str) -> String {
    const MAX_RESOURCE_BYTES: usize = 512;
    if value.len() <= MAX_RESOURCE_BYTES {
        value.to_string()
    } else {
        let end = value
            .char_indices()
            .take_while(|(index, _)| *index < MAX_RESOURCE_BYTES)
            .last()
            .map_or(0, |(index, character)| index + character.len_utf8());
        format!("{}…", &value[..end])
    }
}

fn matches_rule(rule: &Rule, capability: &Capability) -> bool {
    matches_pattern(&rule.tool, &capability.tool)
        && matches_pattern(&rule.resource, &capability.resource)
}

#[cfg(test)]
mod tests;
