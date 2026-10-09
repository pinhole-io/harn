use std::path::PathBuf;
use std::sync::Arc;

use super::file::{FileTool, Kind};
use crate::turns::TurnPlugin;
use superglue::tools::Tool;

/// Plugin id. The default config enables this id.
pub(crate) const ID: &str = "tools-core";

/// Built-in file tools. The default config enables this plugin.
pub(crate) struct ToolsCore {
    root: Arc<PathBuf>,
    host_bins: harn_sandbox::HostBins,
}

impl ToolsCore {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self::with_host_bins(root, harn_sandbox::HostBins::docker())
    }

    pub(crate) fn with_host_bins(root: PathBuf, host_bins: harn_sandbox::HostBins) -> Self {
        Self {
            root: Arc::new(root),
            host_bins,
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
}

impl TurnPlugin for ToolsCore {
    fn id(&self) -> &'static str {
        ID
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        // Each pair is one tool and its sandbox. Change a tool to
        // `SandboxType::Bubblewrap` here to run that tool inside Sandy.
        [
            (Kind::Read, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::List, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Write, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Create, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Edit, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Delete, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Shell, harn_sandbox::SandboxType::Bubblewrap),
        ]
        .into_iter()
        .map(|(kind, sandbox)| {
            Arc::new(FileTool {
                root: Arc::clone(&self.root),
                kind,
                sandbox,
                host_bins: self.host_bins.clone(),
            }) as Arc<dyn Tool>
        })
        .collect()
    }
}
