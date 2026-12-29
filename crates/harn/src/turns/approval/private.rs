use super::types::StoredRule;
use super::*;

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

    #[cfg(test)]
    pub(crate) async fn check_with_policy(
        &self,
        tool: &str,
        arguments: &serde_json::Value,
        projected_resource: Option<&str>,
        projected_detail: Option<&'static str>,
        skip_approvals_allowed: bool,
        exact_unattended_rule: bool,
    ) -> Result<(), &'static str> {
        self.check_with_policy_detail(
            tool,
            arguments,
            projected_resource,
            projected_detail,
            skip_approvals_allowed,
            exact_unattended_rule,
        )
        .await
        .map_err(|failure| match failure {
            ApprovalFailure::Denied(reason) => reason,
            ApprovalFailure::InvalidInput(_) => "invalid patch",
        })
    }

    pub(crate) async fn check_with_policy_detail(
        &self,
        tool: &str,
        arguments: &serde_json::Value,
        projected_resource: Option<&str>,
        projected_detail: Option<&'static str>,
        skip_approvals_allowed: bool,
        exact_unattended_rule: bool,
    ) -> Result<(), ApprovalFailure> {
        let resources = resources_for(tool, arguments, projected_resource)?;
        if resources.iter().any(|resource| {
            self.policy.lua_verdict(tool, arguments, resource) == harn_lua::Verdict::Deny
        }) {
            return Err(ApprovalFailure::Denied("tool denied by policy"));
        }
        if self.policy.skip_approvals && skip_approvals_allowed {
            return Ok(());
        }
        let mut pending = Vec::new();
        for resource in resources {
            let capability = Capability {
                tool: tool.to_string(),
                resource,
            };
            match self
                .decision_for(
                    &capability,
                    exact_unattended_rule,
                    self.policy
                        .lua_verdict(tool, arguments, &capability.resource),
                )
                .await
            {
                PolicyDecision::Allow => {}
                PolicyDecision::Deny => {
                    return Err(ApprovalFailure::Denied("tool denied by policy"));
                }
                PolicyDecision::Ask => pending.push(capability),
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        if !self.interactive {
            return Err(ApprovalFailure::Denied("tool requires approval"));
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
        let answer = match self.input.request(question).await {
            Ok(answer) => answer,
            Err(_) => {
                self.emit_unanswered("tool").await;
                return Err(ApprovalFailure::Denied("tool approval unavailable"));
            }
        };
        let InputAnswer::Approval { decision, scope } = answer else {
            return Err(ApprovalFailure::Denied("invalid tool approval"));
        };
        let resources: Vec<String> = pending
            .iter()
            .map(|capability| safe_resource(tool, &capability.resource))
            .collect();
        self.emit_tool_approval(tool, &resources, decision, scope)
            .await;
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
                        .map_err(|_| ApprovalFailure::Denied("approval persistence failed"))?;
                }
            }
        }
        if selected == PolicyDecision::Allow {
            Ok(())
        } else {
            Err(ApprovalFailure::Denied("tool denied by user"))
        }
    }

    pub(super) async fn decision_for(
        &self,
        capability: &Capability,
        exact_unattended_rule: bool,
        lua: harn_lua::Verdict,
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
        if lua == harn_lua::Verdict::Deny {
            return PolicyDecision::Deny;
        }
        let mut configured = if lua == harn_lua::Verdict::Ask && configured == PolicyDecision::Allow
        {
            PolicyDecision::Ask
        } else {
            configured
        };
        let exact_locked = exact_resource
            && configured_rule.is_none_or(|rule| {
                rule.tool != capability.tool || rule.resource != capability.resource
            });
        if lua == harn_lua::Verdict::Allow
            && configured == PolicyDecision::Ask
            && configured_rule.is_none()
            && !exact_locked
        {
            configured = PolicyDecision::Allow;
        }
        let unattended_exact = !self.interactive && exact_unattended_rule;
        if self.trusted.load(Ordering::Relaxed)
            && configured == PolicyDecision::Ask
            && !exact_resource
            && !unattended_exact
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

pub(super) fn matches_pattern(pattern: &str, value: &str) -> bool {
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

pub(super) fn normalize_path(value: &str) -> String {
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

pub(super) fn load_rules(path: &Path) -> Vec<StoredRule> {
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
pub(super) fn write_private(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn write_private(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    std::fs::write(path, bytes)
}

#[cfg(unix)]
pub(super) fn set_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = std::fs::metadata(path) {
        let mut permissions = metadata.permissions();
        permissions.set_mode(0o600);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

#[cfg(not(unix))]
pub(super) fn set_private(_path: &Path) {}
