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
        }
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
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct Capability {
    tool: String,
    resource: String,
}

impl ApprovalGate {
    #[cfg(test)]
    pub(crate) async fn check(
        &self,
        tool: &str,
        arguments: &serde_json::Value,
    ) -> Result<(), &'static str> {
        self.check_with_policy(tool, arguments, None, None, true, false)
            .await
    }

    pub(crate) async fn check_with_policy(
        &self,
        tool: &str,
        arguments: &serde_json::Value,
        projected_resource: Option<&str>,
        projected_detail: Option<&'static str>,
        skip_approvals_allowed: bool,
        exact_unattended_rule: bool,
    ) -> Result<(), &'static str> {
        if self.policy.skip_approvals && skip_approvals_allowed {
            return Ok(());
        }
        let resources = resources_for(tool, arguments, projected_resource)?;
        let mut pending = Vec::new();
        for resource in resources {
            let capability = Capability {
                tool: tool.to_string(),
                resource,
            };
            match self.decision_for(&capability, exact_unattended_rule).await {
                PolicyDecision::Allow => {}
                PolicyDecision::Deny => return Err("tool denied by policy"),
                PolicyDecision::Ask => pending.push(capability),
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        if !self.interactive {
            return Err("tool requires approval");
        }
        let detail = if pending
            .iter()
            .any(|capability| capability.resource.starts_with("destructive://"))
        {
            "This command can delete data or change the system.".to_string()
        } else {
            projected_detail
                .map(str::to_string)
                .unwrap_or_else(|| approval_detail(tool))
        };
        let question = InputQuestion::Approval {
            tool: tool.to_string(),
            resources: pending
                .iter()
                .map(|capability| capability.resource.clone())
                .collect(),
            detail,
        };
        let answer = self
            .input
            .request(question)
            .await
            .map_err(|_| "tool approval unavailable")?;
        let InputAnswer::Approval { decision, scope } = answer else {
            return Err("invalid tool approval");
        };
        let selected = match decision {
            ApprovalDecision::Allow => PolicyDecision::Allow,
            ApprovalDecision::Deny => PolicyDecision::Deny,
        };
        match scope {
            ApprovalScope::Once => {}
            ApprovalScope::Session => {
                let mut session = self.session.lock().await;
                for capability in &pending {
                    session.insert(capability.clone(), selected);
                }
            }
            ApprovalScope::Project => {
                for capability in &pending {
                    self.policy
                        .project
                        .remember(capability, selected)
                        .map_err(|_| "approval persistence failed")?;
                }
            }
        }
        if selected == PolicyDecision::Allow {
            Ok(())
        } else {
            Err("tool denied by user")
        }
    }

    async fn decision_for(
        &self,
        capability: &Capability,
        exact_unattended_rule: bool,
    ) -> PolicyDecision {
        let configured_rule = self
            .policy
            .rules
            .iter()
            .rev()
            .find(|rule| matches_rule(rule, capability));
        let configured = configured_rule.map_or_else(
            || {
                if self.policy.safe_defaults {
                    default_decision(&capability.tool)
                } else {
                    PolicyDecision::Allow
                }
            },
            |rule| rule.decision,
        );
        let exact_resource = capability.resource.starts_with("credential://")
            || capability.resource.starts_with("destructive://")
            || capability.resource.starts_with("client://")
            || capability.resource.starts_with("mcp://");
        let configured = if ((!self.interactive && exact_unattended_rule) || exact_resource)
            && configured == PolicyDecision::Allow
            && configured_rule.is_none_or(|rule| {
                rule.tool != capability.tool || rule.resource != capability.resource
            }) {
            PolicyDecision::Ask
        } else {
            configured
        };
        if self.trusted.load(Ordering::Relaxed)
            && configured == PolicyDecision::Ask
            && !exact_resource
        {
            return PolicyDecision::Allow;
        }
        if configured == PolicyDecision::Ask {
            if !self.interactive && exact_unattended_rule {
                PolicyDecision::Ask
            } else {
                self.session
                    .lock()
                    .await
                    .get(capability)
                    .copied()
                    .or_else(|| self.policy.project.get(capability))
                    .unwrap_or(PolicyDecision::Ask)
            }
        } else {
            configured
        }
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
) -> Result<Vec<String>, &'static str> {
    if let Some(resource) = projected_resource {
        return Ok(vec![bounded(resource)]);
    }
    if tool == "apply_patch" {
        let patch = arguments
            .get("patch")
            .and_then(serde_json::Value::as_str)
            .ok_or("invalid arguments")?;
        let paths = crate::plugins::tools_core::header_paths(patch).map_err(|_| "invalid patch")?;
        if paths.is_empty() {
            return Err("invalid patch");
        }
        return Ok(paths
            .into_iter()
            .map(|path| bounded(&normalize_path(&path)))
            .collect());
    }
    Ok(vec![resource(tool, arguments)])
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
    if matches!(tool, "shell" | "process_start") {
        return "workspace://command".to_string();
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

fn matches_pattern(pattern: &str, value: &str) -> bool {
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

fn normalize_path(value: &str) -> String {
    let absolute = value.starts_with('/');
    let mut parts = Vec::new();
    for part in value.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                let _ = parts.pop();
            }
            part => parts.push(part),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

#[derive(Clone)]
struct ProjectStore {
    path: PathBuf,
    workspace: String,
    rules: Arc<std::sync::Mutex<Vec<StoredRule>>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRule {
    workspace: String,
    tool: String,
    resource: String,
    decision: String,
}

impl ProjectStore {
    fn new(workspace: &str) -> Self {
        let home = std::env::var_os("HARN_HOME")
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".harn").into_os_string())
            })
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".harn"));
        let path = home.join("approvals.toml");
        let rules = load_rules(&path);
        Self {
            path,
            workspace: workspace.to_string(),
            rules: Arc::new(std::sync::Mutex::new(rules)),
        }
    }

    fn get(&self, capability: &Capability) -> Option<PolicyDecision> {
        let rules = self.rules.lock().ok()?;
        rules
            .iter()
            .rev()
            .find(|rule| {
                rule.workspace == self.workspace
                    && rule.tool == capability.tool
                    && rule.resource == capability.resource
            })
            .and_then(|rule| match rule.decision.as_str() {
                "allow" => Some(PolicyDecision::Allow),
                "deny" => Some(PolicyDecision::Deny),
                _ => None,
            })
    }

    fn remember(
        &self,
        capability: &Capability,
        decision: PolicyDecision,
    ) -> Result<(), std::io::Error> {
        let mut rules = self
            .rules
            .lock()
            .map_err(|_| std::io::Error::other("approval state poisoned"))?;
        rules.push(StoredRule {
            workspace: self.workspace.clone(),
            tool: capability.tool.clone(),
            resource: capability.resource.clone(),
            decision: match decision {
                PolicyDecision::Allow => "allow".to_string(),
                PolicyDecision::Deny => "deny".to_string(),
                PolicyDecision::Ask => "ask".to_string(),
            },
        });
        if rules.len() > MAX_PROJECT_RULES {
            let excess = rules.len() - MAX_PROJECT_RULES;
            rules.drain(..excess);
        }
        let parent = self.path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        std::fs::create_dir_all(parent)?;
        let temp = self.path.with_extension("toml.tmp");
        let text = toml::to_string(&ApprovalFile {
            rules: rules.clone(),
        })
        .map_err(|_| std::io::Error::other("invalid approval state"))?;
        std::fs::write(&temp, text)?;
        std::fs::rename(temp, &self.path)?;
        set_private(&self.path);
        Ok(())
    }
}

#[derive(Serialize)]
struct ApprovalFile {
    rules: Vec<StoredRule>,
}

fn load_rules(path: &Path) -> Vec<StoredRule> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > MAX_APPROVAL_FILE_BYTES {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        rules: Vec<StoredRule>,
    }
    toml::from_str::<File>(&text)
        .ok()
        .map(|file| file.rules.into_iter().take(MAX_PROJECT_RULES).collect())
        .unwrap_or_default()
}

#[cfg(unix)]
fn set_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = std::fs::metadata(path) {
        let mut permissions = metadata.permissions();
        permissions.set_mode(0o600);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

#[cfg(not(unix))]
fn set_private(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_tools_are_allowed_by_default() {
        let policy = ApprovalPolicy::safe(Path::new("."));
        let gate = policy.gate(Arc::new(InputBroker::new()), false);
        assert_eq!(
            gate.check("read", &serde_json::json!({"path": "note.txt"}))
                .await,
            Ok(())
        );
        assert_eq!(
            gate.check("plan", &serde_json::json!({"action": "list"}))
                .await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn unattended_mutations_fail_closed() {
        let policy = ApprovalPolicy::safe(Path::new("."));
        let gate = policy.gate(Arc::new(InputBroker::new()), false);
        assert_eq!(
            gate.check(
                "write",
                &serde_json::json!({"path": "note.txt", "content": "x"})
            )
            .await,
            Err("tool requires approval")
        );
        assert_eq!(
            gate.check(
                "apply_patch",
                &serde_json::json!({
                    "patch": "*** Begin Patch\n*** Update File: note.txt\n@@\n-a\n+b\n*** End Patch\n"
                })
            )
            .await,
            Err("tool requires approval")
        );
    }

    #[tokio::test]
    async fn apply_patch_deny_on_one_path_blocks_the_call() {
        let deny = Rule {
            tool: "apply_patch".to_string(),
            resource: "secret.txt".to_string(),
            decision: PolicyDecision::Deny,
        };
        let policy = ApprovalPolicy::with_rules(Path::new("."), vec![deny]);
        let gate = policy.gate(Arc::new(InputBroker::new()), false);
        assert_eq!(
            gate.check(
                "apply_patch",
                &serde_json::json!({
                    "patch": "*** Begin Patch\n*** Update File: note.txt\n@@\n-a\n+b\n*** Update File: secret.txt\n@@\n-x\n+y\n*** End Patch\n"
                })
            )
            .await,
            Err("tool denied by policy")
        );
    }

    #[tokio::test]
    async fn skipped_approvals_allow_unattended_mutations_and_override_deny() {
        let deny = Rule {
            tool: "*".to_string(),
            resource: "*".to_string(),
            decision: PolicyDecision::Deny,
        };
        let policy = ApprovalPolicy::with_rules(Path::new("."), vec![deny]).skipping_approvals();
        let gate = policy.gate(Arc::new(InputBroker::new()), false);
        assert_eq!(
            gate.check(
                "write",
                &serde_json::json!({"path": "note.txt", "content": "x"})
            )
            .await,
            Ok(())
        );
        assert_eq!(
            gate.check("shell", &serde_json::json!({"command": "ls"}))
                .await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn plugin_can_prevent_skipped_approval_bypass() {
        let deny = Rule {
            tool: "fake_addon_tool".to_string(),
            resource: "addon://network".to_string(),
            decision: PolicyDecision::Deny,
        };
        let policy = ApprovalPolicy::with_rules(Path::new("."), vec![deny]).skipping_approvals();
        let gate = policy.gate(Arc::new(InputBroker::new()), false);
        assert_eq!(
            gate.check_with_policy(
                "fake_addon_tool",
                &serde_json::json!({"secret": "marker"}),
                Some("addon://network"),
                Some("This fake tool can access the network."),
                false,
                false,
            )
            .await,
            Err("tool denied by policy")
        );
    }

    #[tokio::test]
    async fn unattended_plugin_call_accepts_an_exact_rule() {
        let allow = Rule {
            tool: "activate_addon".to_string(),
            resource: "addon://enabled".to_string(),
            decision: PolicyDecision::Allow,
        };
        let policy = ApprovalPolicy::with_rules(Path::new("."), vec![allow]);
        let gate = policy.gate(Arc::new(InputBroker::new()), false);
        assert_eq!(
            gate.check_with_policy(
                "activate_addon",
                &serde_json::json!({}),
                Some("addon://enabled"),
                None,
                false,
                true,
            )
            .await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn unattended_plugin_call_rejects_a_wildcard_allow_rule() {
        let allow = Rule {
            tool: "*".to_string(),
            resource: "*".to_string(),
            decision: PolicyDecision::Allow,
        };
        let policy = ApprovalPolicy::with_rules(Path::new("."), vec![allow]);
        let gate = policy.gate(Arc::new(InputBroker::new()), false);
        assert_eq!(
            gate.check_with_policy(
                "activate_addon",
                &serde_json::json!({}),
                Some("addon://enabled"),
                None,
                false,
                true,
            )
            .await,
            Err("tool requires approval")
        );
    }

    #[tokio::test]
    async fn credential_resource_rejects_a_wildcard_allow_rule() {
        let allow = Rule {
            tool: "*".to_string(),
            resource: "*".to_string(),
            decision: PolicyDecision::Allow,
        };
        let policy = ApprovalPolicy::with_rules(Path::new("."), vec![allow]);
        let gate = policy.gate(Arc::new(InputBroker::new()), false);
        assert_eq!(
            gate.check_with_policy(
                "agentic_crawl",
                &serde_json::json!({"credential": "github"}),
                Some("credential://github/https://github.com"),
                None,
                false,
                false,
            )
            .await,
            Err("tool requires approval")
        );
    }

    #[tokio::test]
    async fn destructive_shell_rejects_a_wildcard_allow_rule() {
        let allow = Rule {
            tool: "shell".to_string(),
            resource: "*".to_string(),
            decision: PolicyDecision::Allow,
        };
        let policy = ApprovalPolicy::with_rules(Path::new("."), vec![allow]);
        let gate = policy.gate(Arc::new(InputBroker::new()), false);
        assert_eq!(
            gate.check_with_policy(
                "shell",
                &serde_json::json!({"command": "rm file.txt"}),
                Some("destructive://rm file.txt"),
                None,
                true,
                false,
            )
            .await,
            Err("tool requires approval")
        );
    }

    #[tokio::test]
    async fn destructive_shell_accepts_an_exact_allow_rule() {
        let allow = Rule {
            tool: "shell".to_string(),
            resource: "destructive://rm file.txt".to_string(),
            decision: PolicyDecision::Allow,
        };
        let policy = ApprovalPolicy::with_rules(Path::new("."), vec![allow]);
        let gate = policy.gate(Arc::new(InputBroker::new()), false);
        assert_eq!(
            gate.check_with_policy(
                "shell",
                &serde_json::json!({"command": "rm file.txt"}),
                Some("destructive://rm file.txt"),
                None,
                true,
                false,
            )
            .await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn skip_approvals_also_skips_destructive_shell() {
        let policy = ApprovalPolicy::with_rules(Path::new("."), Vec::new()).skipping_approvals();
        let gate = policy.gate(Arc::new(InputBroker::new()), false);
        assert_eq!(
            gate.check_with_policy(
                "shell",
                &serde_json::json!({"command": "rm file.txt"}),
                Some("destructive://rm file.txt"),
                None,
                true,
                false,
            )
            .await,
            Ok(())
        );
    }

    #[test]
    fn trailing_resource_prefix_matches_only_that_tree() {
        let rule = Rule {
            tool: "write".to_string(),
            resource: "/workspace/**".to_string(),
            decision: PolicyDecision::Deny,
        };
        assert!(matches_rule(
            &rule,
            &Capability {
                tool: "write".to_string(),
                resource: "/workspace/note.txt".to_string(),
            }
        ));
        assert!(!matches_rule(
            &rule,
            &Capability {
                tool: "write".to_string(),
                resource: "/other/note.txt".to_string(),
            }
        ));
    }
}
