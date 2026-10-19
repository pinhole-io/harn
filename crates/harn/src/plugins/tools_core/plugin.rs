use std::path::PathBuf;
use std::sync::Arc;

use super::file::{FileTool, Kind};
use crate::turns::{ApprovalResourceProjector, PluginTool, TurnPlugin};
use superglue::tools::Tool;

/// Plugin id. The default config enables this id.
pub(crate) const ID: &str = "tools-core";

/// Built-in file tools. The default config enables this plugin.
pub(crate) struct ToolsCore {
    root: Arc<PathBuf>,
    host_bins: harn_sandbox::HostBins,
    shell_host: bool,
}

impl ToolsCore {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self::with_host_bins(root, harn_sandbox::HostBins::docker())
    }

    pub(crate) fn with_host_bins(root: PathBuf, host_bins: harn_sandbox::HostBins) -> Self {
        Self {
            root: Arc::new(root),
            host_bins,
            shell_host: false,
        }
    }

    /// `HARN_WORKSPACE` when it is set and not blank. Otherwise the process cwd.
    pub(crate) fn from_env() -> Self {
        let root = match std::env::var("HARN_WORKSPACE") {
            Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim()),
            _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        };
        Self::new(root)
    }

    pub(crate) fn with_configured_bins(mut self, host_bins: harn_sandbox::HostBins) -> Self {
        self.host_bins = host_bins;
        self
    }

    pub(crate) fn with_shell_host(mut self, shell_host: bool) -> Self {
        self.shell_host = shell_host;
        self
    }

    fn with_root(&self, root: PathBuf) -> Self {
        Self {
            root: Arc::new(root),
            host_bins: self.host_bins.clone(),
            shell_host: self.shell_host,
        }
    }
}

impl TurnPlugin for ToolsCore {
    fn id(&self) -> &'static str {
        ID
    }

    fn for_workspace(&self, workspace: &std::path::Path) -> Option<Arc<dyn TurnPlugin>> {
        Some(Arc::new(self.with_root(workspace.to_path_buf())))
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.file_tools()
            .into_iter()
            .map(|(tool, _)| tool)
            .collect()
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        self.file_tools()
            .into_iter()
            .map(|(tool, kind)| {
                let mut registration = PluginTool::new(tool);
                if kind == Kind::Shell && self.shell_host {
                    registration.approval_resource =
                        Some(shell_approval_resource(Arc::clone(&self.root)));
                }
                registration
            })
            .collect()
    }
}

impl ToolsCore {
    fn file_tools(&self) -> Vec<(Arc<dyn Tool>, Kind)> {
        // Each pair is one tool and its sandbox. Change a tool to
        // `SandboxType::Bubblewrap` here to run that tool inside Sandy.
        [
            (Kind::Read, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::List, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Grep, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Write, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::ApplyPatch, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Delete, harn_sandbox::SandboxType::Bubblewrap),
            (
                Kind::Shell,
                if self.shell_host {
                    harn_sandbox::SandboxType::Host
                } else {
                    harn_sandbox::SandboxType::Bubblewrap
                },
            ),
        ]
        .into_iter()
        .map(|(kind, sandbox)| {
            (
                Arc::new(FileTool {
                    root: Arc::clone(&self.root),
                    kind,
                    sandbox,
                    host_bins: self.host_bins.clone(),
                }) as Arc<dyn Tool>,
                kind,
            )
        })
        .collect()
    }
}

fn shell_approval_resource(root: Arc<PathBuf>) -> ApprovalResourceProjector {
    Arc::new(move |arguments: &serde_json::Value| {
        let command = arguments
            .get("command")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if harn_sandbox::needs_destructive_ask(&root, command) {
            let redacted = crate::utilities::redact::redact_command(command);
            format!("destructive://{redacted}")
        } else {
            "workspace://command".to_string()
        }
    })
}
