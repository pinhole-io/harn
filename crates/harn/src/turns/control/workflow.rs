//! Workflow bundles registered by core and plugins.

use super::state::{Lane, TaskType};

/// Lane used when the chooser omits one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LanePolicy {
    /// Use this lane.
    Fixed(Lane),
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
            lane: LanePolicy::Fixed(Lane::ToolLoop),
            tools: Vec::new(),
            task_type: TaskType::Chat,
            verifier_id: super::verify::UNCHECKED_ID.to_string(),
            criteria: "the reply addresses the user request".to_string(),
            prompt: String::new(),
            max_rounds: tool_loop_rounds.max(1),
            outline: Vec::new(),
        }
    }

    /// Lane used when the chooser omits one.
    pub(crate) fn resolve_lane(&self) -> Lane {
        match &self.lane {
            LanePolicy::Fixed(lane) => *lane,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_is_always_present() {
        let registry = WorkflowRegistry::with_chat(4);
        assert!(registry.only_chat());
        assert_eq!(registry.chat().id, CHAT_ID);
        assert_eq!(registry.chat().max_rounds, 4);
        assert_eq!(registry.chat().resolve_lane(), Lane::ToolLoop);
    }

    #[test]
    fn plugin_workflow_rejects_chat_id() {
        let mut registry = WorkflowRegistry::with_chat(4);
        let err = registry.register(WorkflowSpec {
            id: "chat".to_string(),
            description: "x".to_string(),
            lane: LanePolicy::Fixed(Lane::ToolLoop),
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
}
