use super::*;

mod active_tests;
mod auto_tests;
mod block_tests;
mod child_tests;
mod enqueue_step_tests;
mod implementer_tests;
mod merge_tests;
mod stat_tests;
mod stop_tests;

mod orchestrate;
mod types;

use orchestrate::orchestrate_graph_e2e;
use types::{ProbePlugin, ToolThenFailCompleter};

fn scratch_root(name: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-swarm-{name}-{stamp}"));
    let _ = fs::remove_dir_all(&root);
    root
}

fn waiting_brief(label: &str, dep: &str) -> Brief {
    let mut brief = explorer_brief(label);
    brief.depends_on = vec![dep.to_string()];
    brief
}

/// Store an open run whose only task is a running `not-ready`.
fn seed_blocker(root: &Path, parent: &str) {
    let mut run = new_run("run".to_string(), "seed");
    let mut blocker = new_task("not-ready".to_string(), explorer_brief("blocker"));
    blocker.status = TaskStatus::Running;
    run.tasks.push(blocker);
    save_run(&run_dir(root, parent, "run"), &run).unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(root, parent, "run").unwrap_or_else(|error| panic!("current: {error:?}"));
}

fn explorer_brief(label: &str) -> Brief {
    swarm::parse_brief(&serde_json::json!({
        "label": label,
        "role": "explorer",
        "objective": "Read the crate.",
        "context": "Use the known task facts.",
        "scope": ["src/lib.rs"],
        "allowed_tools": ["read"],
        "output_format": "paths",
        "definition_of_done": "the path is cited",
        "dependency": "dependent",
        "depends_on": ["not-ready"]
    }))
    .unwrap_or_else(|error| panic!("brief: {error:?}"))
}

struct QuietCompleter;

impl crate::turns::Completer for QuietCompleter {
    fn complete<'a>(
        &'a self,
        _request: crate::turns::CompletionRequest<'a>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<crate::turns::ModelReply, crate::turns::CompleterError>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async {
            Ok(crate::turns::ModelReply {
                text: String::new(),
                usage: None,
            })
        })
    }
}

struct FakeWorkspaceTool {
    name: &'static str,
    workspace: std::path::PathBuf,
}

#[async_trait::async_trait]
impl superglue::tools::Tool for FakeWorkspaceTool {
    fn spec(&self) -> superglue::tools::ToolSpec {
        superglue::tools::ToolSpec::new(self.name, serde_json::json!({"type": "object"}))
    }

    async fn call(
        &self,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, superglue::tools::ToolInvokeError> {
        match self.name {
            "shell" => Ok(serde_json::json!({
                "ok": true,
                "exit_code": 0,
                "stdout": "ok",
                "stderr": ""
            })),
            "read" => {
                let path = arguments["path"].as_str().unwrap_or("");
                let body = fs::read_to_string(self.workspace.join(path))
                    .map_err(|e| superglue::tools::ToolInvokeError::handler(e.to_string(), None))?;
                Ok(serde_json::json!({ "content": body }))
            }
            "write" => {
                let path = arguments["path"].as_str().unwrap_or("");
                let content = arguments["content"].as_str().unwrap_or("");
                let full = self.workspace.join(path);
                if let Some(parent) = full.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                fs::write(&full, content)
                    .map_err(|e| superglue::tools::ToolInvokeError::handler(e.to_string(), None))?;
                Ok(serde_json::json!({ "ok": true }))
            }
            _ => Ok(serde_json::json!({ "ok": true })),
        }
    }
}

struct FakeWorkspacePlugin {
    workspace: std::path::PathBuf,
}

impl crate::turns::TurnPlugin for FakeWorkspacePlugin {
    fn spec(&self) -> crate::turns::PluginSpec {
        crate::turns::PluginSpec::named("fake-workspace")
    }

    fn start_runtime<'a>(
        &'a self,
        context: &'a crate::turns::RuntimePluginContext,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<crate::turns::StartedRuntime, crate::turns::TurnError>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            Ok(crate::turns::StartedRuntime::Replace(Arc::new(Self {
                workspace: context.workspace.clone(),
            })))
        })
    }

    fn tool_registrations(&self) -> Vec<crate::turns::PluginTool> {
        ["read", "write", "shell"]
            .into_iter()
            .map(|name| {
                crate::turns::PluginTool::new(Arc::new(FakeWorkspaceTool {
                    name,
                    workspace: self.workspace.clone(),
                }))
            })
            .collect()
    }
}

struct AutoOrchestrateCompleter {
    chooser_calls: std::sync::atomic::AtomicUsize,
    impl_attempts: std::sync::atomic::AtomicUsize,
}
