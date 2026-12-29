use super::private::load_rules;
#[cfg(unix)]
use super::private::{set_private, write_private};
#[cfg(not(unix))]
use super::private::{set_private, write_private};
use super::*;

#[derive(Clone)]
pub(super) struct ProjectStore {
    pub(super) path: PathBuf,
    pub(super) workspace: String,
    pub(super) rules: Arc<std::sync::Mutex<Vec<StoredRule>>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredRule {
    pub(super) workspace: String,
    pub(super) tool: String,
    pub(super) resource: String,
    pub(super) decision: String,
}

impl ProjectStore {
    pub(super) fn new(workspace: &str) -> Self {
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

    pub(super) fn get(&self, capability: &Capability) -> Option<PolicyDecision> {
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

    pub(super) fn remember(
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let temp = parent.join(format!(
            ".approvals.toml.tmp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let text = toml::to_string(&ApprovalFile {
            rules: rules.clone(),
        })
        .map_err(|_| std::io::Error::other("invalid approval state"))?;
        write_private(&temp, text.as_bytes())?;
        std::fs::rename(&temp, &self.path)?;
        set_private(&self.path);
        Ok(())
    }
}

#[derive(Serialize)]
pub(super) struct ApprovalFile {
    pub(super) rules: Vec<StoredRule>,
}
