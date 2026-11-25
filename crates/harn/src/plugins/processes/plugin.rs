use std::path::PathBuf;
use std::sync::Arc;

use super::registry::ProcessRegistry;
use crate::plugins::tools_core::required_str;
use crate::turns::{PluginSpec, StartedRuntime, TurnError, TurnPlugin};
use harn_sandbox::ProcessSnapshot;
use superglue::tools::{Tool, ToolContextPolicy, ToolInvokeError, ToolSpec};

pub(crate) const ID: &str = "processes";
const SPEC: PluginSpec = PluginSpec::new(
    ID,
    "Start and stop background commands for one conversation.",
);

pub(crate) struct Processes {
    root: Arc<PathBuf>,
    registry: ProcessRegistry,
}

impl Processes {
    pub(crate) fn with_host_bins(root: PathBuf, host_bins: harn_sandbox::HostBins) -> Self {
        Self {
            root: Arc::new(root),
            registry: ProcessRegistry::new(host_bins),
        }
    }

    #[cfg(test)]
    pub(crate) async fn running_count(&self) -> usize {
        self.registry
            .list()
            .await
            .into_iter()
            .filter(|(_, snapshot)| snapshot.status == harn_sandbox::ProcessStatus::Running)
            .count()
    }

    #[cfg(test)]
    pub(crate) async fn stop_running(&self) {
        let ids: Vec<String> = self
            .registry
            .list()
            .await
            .into_iter()
            .filter(|(_, snapshot)| snapshot.status == harn_sandbox::ProcessStatus::Running)
            .map(|(id, _)| id)
            .collect();
        for id in ids {
            let _ = self.registry.stop(&id).await;
        }
    }
}

impl TurnPlugin for Processes {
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
            Ok(StartedRuntime::Replace(Arc::new(Self::with_host_bins(
                context.workspace.clone(),
                context.host_bins.clone(),
            ))))
        })
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        [
            ProcessKind::Start,
            ProcessKind::List,
            ProcessKind::Stop,
            ProcessKind::Restart,
            ProcessKind::Status,
        ]
        .into_iter()
        .map(|kind| {
            Arc::new(ProcessTool {
                root: Arc::clone(&self.root),
                registry: self.registry.clone(),
                kind,
            }) as Arc<dyn Tool>
        })
        .collect()
    }

    fn shutdown(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            self.registry.shutdown().await;
        })
    }
}

#[derive(Clone, Copy)]
enum ProcessKind {
    Start,
    List,
    Stop,
    Restart,
    Status,
}

struct ProcessTool {
    root: Arc<PathBuf>,
    registry: ProcessRegistry,
    kind: ProcessKind,
}

#[async_trait::async_trait]
impl Tool for ProcessTool {
    fn spec(&self) -> ToolSpec {
        let (name, description, schema) = match self.kind {
            ProcessKind::Start => (
                "process_start",
                "Start a command that stays up in the workspace sandbox and return its opaque process id. \
Use this instead of shell for a long-running process. shell is for a command that must exit.",
                command_schema(),
            ),
            ProcessKind::List => (
                "process_list",
                "List background process ids and states for this conversation. Does not return command text.",
                empty_schema(),
            ),
            ProcessKind::Stop => (
                "process_stop",
                "Stop one background process by its opaque process id.",
                process_id_schema(),
            ),
            ProcessKind::Restart => (
                "process_restart",
                "Stop and start one background process again with its original command.",
                process_id_schema(),
            ),
            ProcessKind::Status => (
                "process_status",
                "Read the state and bounded output of one background process.",
                process_id_schema(),
            ),
        };
        ToolSpec::new(name, schema).with_description(description)
    }

    fn context_policy(&self) -> ToolContextPolicy {
        ToolContextPolicy::Inline
    }

    async fn call(
        &self,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        let result = match self.kind {
            ProcessKind::Start => {
                let command = required_str(&arguments, "command")
                    .map_err(|message| ToolInvokeError::handler(message, Some("plugin".into())))?;
                self.registry
                    .start(&self.root, command)
                    .await
                    .map(|(process_id, snapshot)| process_result(&process_id, &snapshot))
            }
            ProcessKind::List => Ok(process_list_result(self.registry.list().await)),
            ProcessKind::Stop => {
                let process_id = required_str(&arguments, "process_id")
                    .map_err(|message| ToolInvokeError::handler(message, Some("plugin".into())))?;
                self.registry
                    .stop(process_id)
                    .await
                    .map(|snapshot| process_result(process_id, &snapshot))
            }
            ProcessKind::Restart => {
                let process_id = required_str(&arguments, "process_id")
                    .map_err(|message| ToolInvokeError::handler(message, Some("plugin".into())))?;
                self.registry
                    .restart(&self.root, process_id)
                    .await
                    .map(|snapshot| process_result(process_id, &snapshot))
            }
            ProcessKind::Status => {
                let process_id = required_str(&arguments, "process_id")
                    .map_err(|message| ToolInvokeError::handler(message, Some("plugin".into())))?;
                self.registry
                    .status(process_id)
                    .await
                    .map(|snapshot| process_result(process_id, &snapshot))
            }
        };
        Ok(match result {
            Ok(value) => value,
            Err(message) => serde_json::json!({"ok": false, "error": message}),
        })
    }
}

fn empty_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    })
}

fn command_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {"command": {"type": "string", "maxLength": 16384}},
        "required": ["command"]
    })
}

fn process_id_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {"process_id": {"type": "string", "maxLength": 64}},
        "required": ["process_id"]
    })
}

fn process_result(process_id: &str, snapshot: &ProcessSnapshot) -> serde_json::Value {
    serde_json::json!({
        "ok": true,
        "process_id": process_id,
        "status": status_name(snapshot.status),
        "exit_code": snapshot.exit_code,
        "stdout": snapshot.stdout,
        "stderr": snapshot.stderr,
        "output_truncated": snapshot.output_truncated,
    })
}

fn process_list_result(processes: Vec<(String, ProcessSnapshot)>) -> serde_json::Value {
    let processes: Vec<_> = processes
        .into_iter()
        .map(|(process_id, snapshot)| {
            serde_json::json!({
                "process_id": process_id,
                "status": status_name(snapshot.status),
                "exit_code": snapshot.exit_code,
                "output_truncated": snapshot.output_truncated,
            })
        })
        .collect();
    serde_json::json!({
        "ok": true,
        "processes": processes,
    })
}

fn status_name(status: harn_sandbox::ProcessStatus) -> &'static str {
    match status {
        harn_sandbox::ProcessStatus::Running => "running",
        harn_sandbox::ProcessStatus::Stopping => "stopping",
        harn_sandbox::ProcessStatus::Exited => "exited",
        harn_sandbox::ProcessStatus::Stopped => "stopped",
    }
}
