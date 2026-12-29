use std::path::PathBuf;
use std::sync::Arc;

use super::file::{FileTool, Kind};
use crate::turns::{
    ApprovalResourceProjector, PluginSpec, PluginTool, StartedRuntime, TurnError, TurnPlugin,
};
use superglue::tools::Tool;

/// Plugin id. The default config enables this id.
pub(crate) const ID: &str = "tools-core";
const SPEC: PluginSpec = PluginSpec::new(
    ID,
    "Read, search, and edit workspace files. Run a shell command in the sandbox.",
);

/// Built-in file tools. The default config enables this plugin.
pub(crate) struct ToolsCore {
    root: Arc<PathBuf>,
    host_bins: harn_sandbox::HostBins,
    shell_host: bool,
    client: Option<Arc<crate::turns::ClientSession>>,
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
            client: None,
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
            client: self.client.clone(),
        }
    }

    fn with_client(&self, client: Arc<crate::turns::ClientSession>) -> Self {
        Self {
            root: Arc::clone(&self.root),
            host_bins: self.host_bins.clone(),
            shell_host: self.shell_host,
            client: Some(client),
        }
    }
}

impl TurnPlugin for ToolsCore {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn start_runtime<'a>(
        &'a self,
        context: &'a crate::turns::RuntimePluginContext,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<StartedRuntime, TurnError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let rooted = self
                .with_root(context.workspace.clone())
                .with_shell_host(self.shell_host || context.shell_host)
                .with_client(Arc::clone(&context.client));
            Ok(StartedRuntime::Replace(Arc::new(rooted)))
        })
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
                registration.logged_result = super::audit::projector(Arc::clone(&self.root), kind);
                if let Some(resource) = client_resource(kind, self.client.as_ref()) {
                    registration.approval_resource = Some(resource);
                    registration.skip_approvals_allowed = false;
                    registration.exact_unattended_rule = true;
                    registration.approval_detail =
                        Some("This tool runs in the editor, outside the sandbox.");
                } else if kind == Kind::Shell && self.shell_host {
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
                    client: self.client.clone(),
                }) as Arc<dyn Tool>,
                kind,
            )
        })
        .collect()
    }
}

fn client_resource(
    kind: Kind,
    client: Option<&Arc<crate::turns::ClientSession>>,
) -> Option<ApprovalResourceProjector> {
    let client = client.filter(|client| client.delegate)?;
    let enabled = match kind {
        Kind::Read => client.fs_read,
        Kind::Write => client.fs_write,
        Kind::ApplyPatch => client.fs_read && client.fs_write,
        Kind::Shell => client.terminal,
        Kind::List | Kind::Grep | Kind::Delete => false,
    };
    if !enabled {
        return None;
    }
    Some(Arc::new(move |arguments: &serde_json::Value| match kind {
        Kind::Read => client_path("client://read/", arguments),
        Kind::Write => client_path("client://write/", arguments),
        Kind::ApplyPatch => "client://patch".to_string(),
        Kind::Shell => {
            let command = arguments
                .get("command")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let redacted = crate::utilities::redact::redact_command(command);
            bounded_resource(&format!("client://terminal/{redacted}"))
        }
        Kind::List | Kind::Grep | Kind::Delete => String::new(),
    }))
}

fn client_path(prefix: &str, arguments: &serde_json::Value) -> String {
    let path = arguments
        .get("path")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    bounded_resource(&format!("{prefix}{path}"))
}

fn bounded_resource(value: &str) -> String {
    if value.len() <= 512 {
        value.to_string()
    } else {
        format!("{}…", clip_bytes(value, 511))
    }
}

fn clip_bytes(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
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
