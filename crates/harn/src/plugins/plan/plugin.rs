use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use notepad::{PlanRegistry, PlanToolState, plan_agent_tool, plan_registry_state};
use tokio::sync::RwLock;

use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::turns::{ApprovalResourceProjector, PluginTool, TurnPlugin};

pub(crate) const ID: &str = "plan";

const PLAN_PROMPT: &str = "\
When you come up with a plan, save it with the `plan` tool. \
Investigate first, then `commit` with title, overview, tasks, and verification. \
Use `update` with the same public plan_id to rewrite title, overview, tasks, or other body fields in place. \
Use `delete` to remove a plan the user no longer wants. \
Update the saved plan with `update_task`, `add_note`, and `set_status` as the work moves. \
Do not keep the plan only in the chat.";

pub(crate) struct Plans {
    state: Arc<PlanToolState>,
}

impl Plans {
    pub(crate) fn new(persist_path: PathBuf) -> Self {
        let registry = match PlanRegistry::load(&persist_path) {
            Ok(registry) => registry,
            Err(error) => {
                tracing::warn!(error = %error, "failed to load plan registry");
                PlanRegistry::new()
            }
        };
        Self {
            state: plan_registry_state(
                Arc::new(RwLock::new(registry)),
                persist_path,
                None,
                None,
                None,
            ),
        }
    }
}

impl TurnPlugin for Plans {
    fn id(&self) -> &'static str {
        ID
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        let mut registration = PluginTool::new(plan_agent_tool(Arc::clone(&self.state)));
        registration.retry_policy = notepad::plan_tool_retry_policy();
        registration.approval_resource = Some(plan_action_resource());
        registration.approval_detail =
            Some("This tool can create, update, and delete saved implementation plans.");
        vec![registration]
    }

    fn contribute_prompt<'a>(
        &'a self,
        _context: &'a PromptContext<'_>,
        slots: &'a mut PromptSlots,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), &'static str>> + Send + 'a>> {
        Box::pin(async move { slots.add(PromptSlot::StablePlugin, PLAN_PROMPT) })
    }
}

fn plan_action_resource() -> ApprovalResourceProjector {
    Arc::new(|arguments: &serde_json::Value| {
        let action = arguments
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        format!("plan://{action}")
    })
}
