use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use superglue::tools::{OnToolError, Tool, ToolInvokeError, ToolRetryPolicy, ToolSpec};

use super::coordinator::{
    AgentCoordinator, AgentProfile, AgentTask, public_record, validate_label, validate_prompt,
};
use super::manage::ManageWorktrees;
use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::turns::{Hook, PluginSpec, PluginTool, TurnError, TurnPlugin};

mod agent;
mod task_brief;

#[cfg(test)]
use agent::{agent_ids, finished_agents};
use task_brief::{invalid, repeated_terminal_read};
#[cfg(test)]
use task_brief::{spawn_tasks, swarm_briefs};

const AGENTS_DESCRIPTION_REST: &str = "\
`prompt` is the task. `objective` may replace `prompt`. \
Optional fields are `scope`, `context`, `definition_of_done`, `worktree`, and `depends_on`. \
Set `definition_of_done` to the state that must be true at the end. Judges check that state. \
Omit `scope` to use the workspace root. \
`context` holds plan steps, file paths, or prior findings the child needs. \
Harn attaches the original user request to the child prompt. \
Omit `allowed_tools` to use the role list. \
Roles are `generic`, `explorer`, `implementer`, `tester`, and `reviewer`. \
Omit `role` for generic. \
`worktree` on one child is the top-level field. \
On a `tasks` spawn, set `worktree` on each task. A task that omits `worktree` uses the top-level `worktree`. \
Omit `worktree` or set `shared` to edit the current workspace. \
`log` returns the append-only run timeline. \
`graph` returns `{mermaid}` for the task dependency flowchart. \
Explorer is read-only: `read`, `ls`, and `grep`. \
Generic uses workspace tools except `agents`, `ask_user`, `dispatch`, and `schedules`. \
A child does not receive `web_search`, the headed browser, or `agentic_crawl`. \
Harn `fetch` is available to `generic` only when Charlotte is off. \
`list` returns a JSON array. `spawn` returns `{agents}`. \
`list`, `status`, and `log` wait until every running child replies. \
A later check of that finished reply does not poll. \
After a coding run, use `manage_worktrees` to diff, merge, or remove a task worktree. \
`wait` with `id` returns one record. `wait` with `ids` (array or JSON array string) returns `{agents}`. \
`status`, `wait`, `cancel`, and `resume` accept the spawn `id` or the `task_id`. \
Child agents cannot spawn agents or ask the user directly.";

fn agents_description(cap: usize, orchestrate: bool) -> String {
    let lead = if orchestrate {
        "Manage durable background sub-agents. \
You coordinate. You do not read, edit, search, run commands, or look up the web. \
Client MCP tools stay on this lead. Call them yourself. \
A child has no desk tools. Spawn a child for workspace, shell, or web work. "
    } else {
        "Manage durable background sub-agents. \
Spawn a child only for a chunk of work. Do the rest of the turn yourself. "
    };
    let spawn = if orchestrate {
        format!(
            "Spawn one child with `label`, `role`, and `prompt`. \
Use `tasks` (one to {cap}) only to start several children. \
Each child needs `label` and `prompt`. "
        )
    } else {
        format!(
            "Spawn with `tasks` (one to {cap}) or with singular `label`, `profile`, and `prompt`. "
        )
    };
    format!("{lead}{spawn}{AGENTS_DESCRIPTION_REST}")
}

pub(crate) struct Agents {
    coordinator: Arc<AgentCoordinator>,
    parent_id: Option<String>,
}

impl Agents {
    pub(crate) fn new(coordinator: Arc<AgentCoordinator>) -> Self {
        Self {
            coordinator,
            parent_id: None,
        }
    }

    fn for_parent(&self, parent_id: &str) -> Self {
        Self {
            coordinator: Arc::clone(&self.coordinator),
            parent_id: Some(parent_id.to_string()),
        }
    }
}

const SPEC: PluginSpec = PluginSpec::new("agents", "Start child agents from this conversation.");

impl TurnPlugin for Agents {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let Some(parent_id) = self.parent_id.clone() else {
            return Vec::new();
        };
        vec![
            Arc::new(AgentsTool::new(
                Arc::clone(&self.coordinator),
                parent_id.clone(),
            )),
            Arc::new(ManageWorktrees::new(
                Arc::clone(&self.coordinator),
                parent_id,
            )),
        ]
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        self.tools()
            .into_iter()
            .map(|tool| {
                let mut registration = PluginTool::new(tool);
                // A bad brief is data for the lead, not a reason to end the turn.
                registration.retry_policy = ToolRetryPolicy {
                    on_error: OnToolError::Skip,
                };
                registration
            })
            .collect()
    }

    fn for_runtime(&self, parent_id: &str) -> Option<Arc<dyn TurnPlugin>> {
        Some(Arc::new(self.for_parent(parent_id)))
    }

    fn contribute_prompt<'a>(
        &'a self,
        _context: &'a PromptContext<'_>,
        slots: &'a mut PromptSlots,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), &'static str>> + Send + 'a>>
    {
        Box::pin(async move {
            let Some(parent_id) = &self.parent_id else {
                return Ok(());
            };
            if let Some(text) = self.coordinator.pending_result_prompt(parent_id) {
                slots.add(PromptSlot::DynamicPlugin, &text)?;
            }
            Ok(())
        })
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), TurnError>> + Send + 'a>>
    {
        let Some(parent_id) = self.parent_id.clone() else {
            return Box::pin(async { Ok(()) });
        };
        if !matches!(hook, Hook::AfterModel(_)) {
            return Box::pin(async { Ok(()) });
        }
        let coordinator = Arc::clone(&self.coordinator);
        Box::pin(async move {
            coordinator.mark_results_delivered(&parent_id).await;
            Ok(())
        })
    }
}

struct AgentsTool {
    coordinator: Arc<AgentCoordinator>,
    parent_id: String,
    told: AtomicBool,
    inspected: Mutex<HashSet<String>>,
}

impl AgentsTool {
    fn new(coordinator: Arc<AgentCoordinator>, parent_id: String) -> Self {
        Self {
            coordinator,
            parent_id,
            told: AtomicBool::new(false),
            inspected: Mutex::new(HashSet::new()),
        }
    }

    fn reset_told(&self) {
        self.told.store(false, Ordering::Release);
        match self.inspected.lock() {
            Ok(mut set) => set.clear(),
            Err(poisoned) => poisoned.into_inner().clear(),
        }
    }

    fn already_inspected(&self, id: &str) -> bool {
        match self.inspected.lock() {
            Ok(set) => set.contains(id),
            Err(poisoned) => poisoned.into_inner().contains(id),
        }
    }

    fn mark_inspected<'a>(&self, ids: impl IntoIterator<Item = &'a str>) {
        let mut set = match self.inspected.lock() {
            Ok(set) => set,
            Err(poisoned) => poisoned.into_inner(),
        };
        for id in ids {
            set.insert(id.to_string());
        }
    }

    async fn settled_records(
        &self,
    ) -> Result<Vec<super::coordinator::AgentRecord>, ToolInvokeError> {
        let mut records = self.coordinator.list(&self.parent_id).await;
        if records.iter().any(|record| !record.state.terminal()) {
            self.reset_told();
            for record in &records {
                if !record.state.terminal() {
                    self.coordinator
                        .wait(&self.parent_id, &record.id)
                        .await
                        .map_err(invalid)?;
                }
            }
            records = self.coordinator.list(&self.parent_id).await;
        }
        Ok(records)
    }

    /// Wait for every running child, then return their records.
    ///
    /// `None` means this parent already received that finished snapshot.
    async fn snapshot(
        &self,
    ) -> Result<Option<Vec<super::coordinator::AgentRecord>>, ToolInvokeError> {
        let records = self.settled_records().await?;
        if repeated_terminal_read(
            &self.told,
            !records.is_empty(),
            records.iter().all(|record| record.state.terminal()),
        ) {
            return Ok(None);
        }
        Ok(Some(records))
    }

    fn mark_told(&self, any: bool, all_terminal: bool) {
        self.told.store(any && all_terminal, Ordering::Release);
    }
}

#[cfg(test)]
mod tests;
