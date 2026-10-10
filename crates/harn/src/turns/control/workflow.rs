//! Workflow bundles registered by core and plugins.

use super::state::{Lane, TaskType};

/// How a workflow chooses its lane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LanePolicy {
    /// Always use this lane. Plugin workflows construct this variant.
    #[allow(dead_code)]
    Fixed(Lane),
    /// Code picks Answer, ToolLoop, or PlanExecute from the request.
    Auto,
}

/// One registered workflow bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkflowSpec {
    pub(crate) id: String,
    pub(crate) description: String,
    pub(crate) lane: LanePolicy,
    /// Tool names to keep. Empty means the full conversation registry.
    pub(crate) tools: Vec<String>,
    pub(crate) task_type: TaskType,
    pub(crate) verifier_id: String,
    pub(crate) criteria: String,
    pub(crate) prompt: String,
    pub(crate) max_rounds: u32,
    /// Optional outline that seeds Plan. Empty means the model drafts the plan.
    pub(crate) outline: Vec<String>,
}

impl WorkflowSpec {
    pub(crate) fn chat(tool_loop_rounds: u32) -> Self {
        Self {
            id: CHAT_ID.to_string(),
            description: "General chat, lookups, and small tool tasks.".to_string(),
            lane: LanePolicy::Auto,
            tools: Vec::new(),
            task_type: TaskType::Chat,
            verifier_id: super::verify::UNCHECKED_ID.to_string(),
            criteria: "the reply addresses the user request".to_string(),
            prompt: String::new(),
            max_rounds: tool_loop_rounds.max(1),
            outline: Vec::new(),
        }
    }

    pub(crate) fn resolve_lane(&self, request: &str) -> Lane {
        match &self.lane {
            LanePolicy::Fixed(lane) => clamp_lane(*lane),
            LanePolicy::Auto => auto_lane(request),
        }
    }
}

/// Reserved built-in workflow id.
pub(crate) const CHAT_ID: &str = "chat";

/// Workflows available to one conversation runtime.
#[derive(Clone, Debug, Default)]
pub(crate) struct WorkflowRegistry {
    workflows: Vec<WorkflowSpec>,
}

impl WorkflowRegistry {
    pub(crate) fn with_chat(tool_loop_rounds: u32) -> Self {
        Self {
            workflows: vec![WorkflowSpec::chat(tool_loop_rounds)],
        }
    }

    pub(crate) fn get(&self, id: &str) -> Option<&WorkflowSpec> {
        self.workflows.iter().find(|workflow| workflow.id == id)
    }

    pub(crate) fn chat(&self) -> &WorkflowSpec {
        // `with_chat` always inserts `chat` first. `register` cannot replace it.
        match self.workflows.first() {
            Some(workflow) => workflow,
            None => unreachable!("built-in chat workflow is always registered"),
        }
    }

    pub(crate) fn list(&self) -> &[WorkflowSpec] {
        &self.workflows
    }

    #[cfg(test)]
    pub(crate) fn only_chat(&self) -> bool {
        self.workflows.len() == 1 && self.workflows[0].id == CHAT_ID
    }

    /// Insert a plugin workflow. `chat` and duplicate ids fail.
    pub(crate) fn register(&mut self, spec: WorkflowSpec) -> Result<(), &'static str> {
        if spec.id == CHAT_ID || !valid_workflow_id(&spec.id) {
            return Err("invalid workflow id");
        }
        if self.workflows.iter().any(|existing| existing.id == spec.id) {
            return Err("duplicate workflow");
        }
        self.workflows.push(spec);
        Ok(())
    }
}

/// Collect workflows from plugins. Always includes built-in `chat`.
pub(crate) fn registry_from_plugins(
    plugins: &[std::sync::Arc<dyn crate::turns::TurnPlugin>],
    tool_loop_rounds: u32,
) -> Result<WorkflowRegistry, &'static str> {
    let mut registry = WorkflowRegistry::with_chat(tool_loop_rounds);
    for plugin in plugins {
        for mut spec in plugin.workflows() {
            if !spec.id.contains('/') {
                spec.id = format!("{}/{}", plugin.id(), spec.id);
            }
            if !spec.id.starts_with(&format!("{}/", plugin.id())) {
                return Err("invalid workflow id");
            }
            registry.register(spec)?;
        }
    }
    Ok(registry)
}

fn valid_workflow_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 128 {
        return false;
    }
    let mut parts = id.split('/');
    let Some(plugin) = parts.next() else {
        return false;
    };
    let Some(name) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    valid_segment(plugin) && valid_segment(name)
}

fn valid_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

fn clamp_lane(lane: Lane) -> Lane {
    lane
}

fn auto_lane(request: &str) -> Lane {
    let lower = request.to_ascii_lowercase();
    if looks_like_plan_execute(&lower) {
        return Lane::PlanExecute;
    }
    if is_workspace_lookup(&lower) {
        return Lane::ToolLoop;
    }
    if looks_like_answer_only(&lower) {
        return Lane::Answer;
    }
    Lane::ToolLoop
}

/// True when the request needs a look at the workspace, repo, or project.
pub(crate) fn is_workspace_lookup(request: &str) -> bool {
    let lower = request.to_ascii_lowercase();
    const HINTS: &[&str] = &[
        "this project",
        "the project",
        "this repo",
        "the repo",
        "this repository",
        "the repository",
        "this codebase",
        "the codebase",
        "this workspace",
        "the workspace",
        "this directory",
        "the directory",
        "working directory",
        "what is here",
        "what's here",
    ];
    HINTS.iter().any(|hint| lower.contains(hint))
}

/// True when the line is a short nudge to continue prior work.
pub(crate) fn is_short_nudge(request: &str) -> bool {
    let lower = request.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "why did you stop"
            | "why did you stop?"
            | "do it"
            | "do it."
            | "continue"
            | "continue."
            | "go ahead"
            | "go ahead."
            | "keep going"
            | "keep going."
            | "try again"
            | "try again."
    )
}

/// Read-only tools for a workspace lookup on the chat workflow.
pub(crate) const WORKSPACE_LOOKUP_TOOLS: &[&str] = &["read", "ls"];

fn looks_like_answer_only(lower: &str) -> bool {
    const HINTS: &[&str] = &[
        "what is ",
        "what's ",
        "explain ",
        "why ",
        "how does ",
        "tell me about ",
        "opinion",
        "what do you think",
    ];
    if !HINTS.iter().any(|hint| lower.contains(hint)) {
        return false;
    }
    if is_workspace_lookup(lower) {
        return false;
    }
    !has_tool_signal(lower)
}

fn looks_like_plan_execute(lower: &str) -> bool {
    const HINTS: &[&str] = &[
        "step by step",
        "multi-step",
        "migrate ",
        "refactor all",
        "plan and execute",
        "then update",
        "then change",
        "then deploy",
    ];
    HINTS.iter().any(|hint| lower.contains(hint)) && has_tool_signal(lower)
}

fn has_tool_signal(lower: &str) -> bool {
    const HINTS: &[&str] = &[
        "read ",
        "open ",
        "edit ",
        "write ",
        "create ",
        "delete ",
        "run ",
        "fix ",
        "look at",
        "look in",
        "search ",
        "find ",
        "list ",
        "file",
        "directory",
        "config",
        "install",
        "migrate",
        "deploy",
        "shell",
        "command",
        "test ",
        "build ",
        "lint ",
        "path",
        "`",
    ];
    HINTS.iter().any(|hint| lower.contains(hint))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_is_always_present() {
        let registry = WorkflowRegistry::with_chat(4);
        assert!(registry.only_chat());
        assert_eq!(registry.chat().id, CHAT_ID);
        assert_eq!(registry.chat().max_rounds, 4);
    }

    #[test]
    fn plugin_workflow_rejects_chat_id() {
        let mut registry = WorkflowRegistry::with_chat(4);
        let err = registry.register(WorkflowSpec {
            id: "chat".to_string(),
            description: "x".to_string(),
            lane: LanePolicy::Auto,
            tools: Vec::new(),
            task_type: TaskType::Chat,
            verifier_id: "unchecked".to_string(),
            criteria: "x".to_string(),
            prompt: String::new(),
            max_rounds: 4,
            outline: Vec::new(),
        });
        assert_eq!(err, Err("invalid workflow id"));
    }

    #[test]
    fn auto_lane_defaults_to_tool_loop() {
        assert_eq!(auto_lane("do something useful"), Lane::ToolLoop);
        assert_eq!(auto_lane("what is ownership in rust"), Lane::Answer);
        assert_eq!(auto_lane("what is this project"), Lane::ToolLoop);
        assert_eq!(
            auto_lane("migrate the config then deploy the service"),
            Lane::PlanExecute
        );
    }

    #[test]
    fn short_nudge_matches_common_follow_ups() {
        assert!(is_short_nudge("Why did you stop"));
        assert!(is_short_nudge("go ahead"));
        assert!(!is_short_nudge("what is this project"));
    }
}
