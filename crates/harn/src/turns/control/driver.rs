//! Drivers the host can run. Coding drivers register beside these.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use super::state::{Budget, TaskType};
use super::workflow::WorkflowSpec;
use crate::turns::completion::PromptBlocks;
use crate::turns::hub::{Finished, Job, TurnHub, TurnStop};
use crate::turns::plugin::TurnPrep;

/// One control path. The hub calls [`TurnDriver::run`] by id.
pub(crate) trait TurnDriver: Send + Sync {
    fn id(&self) -> &'static str;
    fn chooser_line(&self) -> &'static str;
    fn budget(&self) -> Budget;
    /// When set, this replaces the workflow task type.
    fn task_override(&self) -> Option<TaskType> {
        None
    }
    fn run<'a>(
        &'a self,
        hub: &'a Arc<TurnHub>,
        job: &'a Job,
        prep: &'a TurnPrep,
        prompt: &'a PromptBlocks,
        tools: &'a superglue::tools::ToolRegistry,
        workflow: &'a WorkflowSpec,
    ) -> Pin<Box<dyn Future<Output = Result<Finished, TurnStop>> + Send + 'a>>;
}

struct AnswerDriver;

impl TurnDriver for AnswerDriver {
    fn id(&self) -> &'static str {
        "answer"
    }

    fn chooser_line(&self) -> &'static str {
        "Chat and explanations. No workspace file tools. Use this for a concept that needs no files and no saved plan. Use this when the user asks to create, update, delete, list, or inspect a Harn skill."
    }

    fn budget(&self) -> Budget {
        Budget::answer()
    }

    fn run<'a>(
        &'a self,
        hub: &'a Arc<TurnHub>,
        job: &'a Job,
        prep: &'a TurnPrep,
        prompt: &'a PromptBlocks,
        tools: &'a superglue::tools::ToolRegistry,
        workflow: &'a WorkflowSpec,
    ) -> Pin<Box<dyn Future<Output = Result<Finished, TurnStop>> + Send + 'a>> {
        Box::pin(async move { hub.act_answer(job, prep, prompt, tools, workflow).await })
    }
}

struct ToolLoopDriver;

impl TurnDriver for ToolLoopDriver {
    fn id(&self) -> &'static str {
        "tool_loop"
    }

    fn chooser_line(&self) -> &'static str {
        "Show, save, or revise one saved plan. Also carry out one pending step of a saved plan. Also start, check, and stop one background process. Also send one future reminder with dispatch. Also ask the user one question. Also run one shell command the user names, such as rm, mv, or git status. A single process lifecycle is not plan_execute. One pending step of a saved plan is not plan_execute. Do not use this for a concept, a lookup, a citation, a code change, or a multi-step plan."
    }

    fn budget(&self) -> Budget {
        Budget::tool_loop()
    }

    fn run<'a>(
        &'a self,
        hub: &'a Arc<TurnHub>,
        job: &'a Job,
        prep: &'a TurnPrep,
        prompt: &'a PromptBlocks,
        tools: &'a superglue::tools::ToolRegistry,
        workflow: &'a WorkflowSpec,
    ) -> Pin<Box<dyn Future<Output = Result<Finished, TurnStop>> + Send + 'a>> {
        Box::pin(async move {
            hub.act_tool_loop(
                job,
                prep,
                prompt,
                tools,
                workflow,
                super::machine::TOOL_LOOP,
            )
            .await
        })
    }
}

/// Host drivers. Coding drivers are added by [`crate::plugins::coding::drivers`].
pub(crate) fn host_drivers() -> Vec<Arc<dyn TurnDriver>> {
    vec![Arc::new(AnswerDriver), Arc::new(ToolLoopDriver)]
}

/// Every driver the process can run.
pub(crate) fn catalog() -> Vec<Arc<dyn TurnDriver>> {
    let mut drivers = host_drivers();
    drivers.extend(crate::plugins::coding::drivers());
    drivers
}

/// Drivers named by `ids`, in that order.
pub(crate) fn drivers_for(ids: &[&str]) -> Vec<Arc<dyn TurnDriver>> {
    let all = catalog();
    ids.iter()
        .filter_map(|id| all.iter().find(|driver| driver.id() == *id).cloned())
        .collect()
}

pub(crate) fn budget_for(drivers: &[Arc<dyn TurnDriver>], id: &str) -> Budget {
    drivers
        .iter()
        .find(|driver| driver.id() == id)
        .map(|driver| driver.budget())
        .unwrap_or_else(Budget::tool_loop)
}

pub(crate) fn task_for(drivers: &[Arc<dyn TurnDriver>], id: &str, fallback: TaskType) -> TaskType {
    drivers
        .iter()
        .find(|driver| driver.id() == id)
        .and_then(|driver| driver.task_override())
        .unwrap_or(fallback)
}
