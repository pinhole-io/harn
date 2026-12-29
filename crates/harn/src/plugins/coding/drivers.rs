//! Coding control paths. The host calls these by id.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio::sync::Mutex;

use crate::turns::control::{
    FailureTracker, ToolRoundLimit, intersect_tools, with_workflow_prompt,
};
use crate::turns::{
    Budget, Finished, Job, LoopLane, PromptBlocks, TaskType, TurnDriver, TurnHub, TurnPrep,
    TurnStop, WorkflowSpec,
};

const READ_TOOLS: &[&str] = &[
    "read",
    "ls",
    "grep",
    "process_list",
    "process_status",
    "ask_user",
];

const READ_PROMPT: &str = "Inspect the workspace with read-only tools. Do not edit files, run commands, \
or fetch network resources. Cite the paths you used. Do not claim you changed a file.";

const RESEARCH_TOOLS: &[&str] = &[
    "read",
    "ls",
    "grep",
    "fetch",
    "web_search",
    "agentic_crawl",
    "plan",
];

const RESEARCH_NOTE: &str = "\
This turn is research. Use read and lookup tools only. \
Use `grep` to find text across workspace files. \
For public-web research, call `web_search` on this turn. \
Use `agentic_crawl` on a result URL. `agentic_crawl` opens the headed browser. \
Do not spawn agents for that search. \
Cite each file path and URL you use. \
Do not edit files, run commands, or change workspace state. \
You may record findings with the `plan` tool. Do not invent a plan id.";

async fn run_research(
    hub: &Arc<TurnHub>,
    job: &Job,
    prep: &TurnPrep,
    prompt: &PromptBlocks,
    tools: &superglue::tools::ToolRegistry,
    workflow: &WorkflowSpec,
) -> Result<Finished, TurnStop> {
    let mut prompt = with_workflow_prompt(prompt, workflow);
    prompt.volatile.push(RESEARCH_NOTE.to_string());
    let scoped = intersect_tools(tools, &workflow.tools).await;
    let scoped = intersect_tools(&scoped, RESEARCH_TOOLS).await;
    let rounds = workflow.max_rounds.max(1);
    let tracker = Arc::new(Mutex::new(FailureTracker::default()));
    let result = hub
        .drive_limited(
            job,
            prep,
            &prompt,
            &scoped,
            ToolRoundLimit {
                max_tool_rounds: rounds,
                failures: Arc::clone(&tracker),
                answer_after_tool_cap: false,
            },
        )
        .await;
    let tracker = tracker.lock().await;
    if tracker.stuck {
        if let Ok(mut finished) = result {
            finished.reply.text = format!(
                "{}\n\nStopped: the same tool failure repeated.",
                finished.reply.text
            );
            return Ok(finished);
        }
        return Err(TurnStop::Static("same tool failure twice"));
    }
    result
}

struct ReadDriver;

impl TurnDriver for ReadDriver {
    fn id(&self) -> &'static str {
        "read"
    }

    fn chooser_line(&self) -> &'static str {
        "Where a type or a file is defined, or the user asks to read a file and report what it says. The user does not ask to cite, compare, or investigate. Do not edit."
    }

    fn budget(&self) -> Budget {
        Budget::read()
    }

    fn task_override(&self) -> Option<TaskType> {
        Some(TaskType::Lookup)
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
                LoopLane {
                    prompt: READ_PROMPT,
                    allowlist: READ_TOOLS,
                },
            )
            .await
        })
    }
}

struct CodeDriver;

impl TurnDriver for CodeDriver {
    fn id(&self) -> &'static str {
        "code"
    }

    fn chooser_line(&self) -> &'static str {
        "The user asks to change, fix, or implement code, or to make a test pass. Tests must pass before the work is done."
    }

    fn budget(&self) -> Budget {
        Budget::code()
    }

    fn task_override(&self) -> Option<TaskType> {
        Some(TaskType::Code)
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
        let _ = tools;
        Box::pin(async move { hub.run_code_graph(job, prep, prompt, workflow).await })
    }
}

struct ResearchDriver;

impl TurnDriver for ResearchDriver {
    fn id(&self) -> &'static str {
        "research"
    }

    fn chooser_line(&self) -> &'static str {
        "The user asks to cite, investigate, or compare, including a file in this project. Also a public-web question. Do not use this to read a file and report what it says. Do not edit."
    }

    fn budget(&self) -> Budget {
        Budget::tool_loop()
    }

    fn task_override(&self) -> Option<TaskType> {
        Some(TaskType::Research)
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
        Box::pin(async move { run_research(hub, job, prep, prompt, tools, workflow).await })
    }
}

struct PlanDriver;

impl TurnDriver for PlanDriver {
    fn id(&self) -> &'static str {
        "plan_execute"
    }

    fn chooser_line(&self) -> &'static str {
        "The user asks for a plan, or for several steps carried out in this turn. Drafted steps are saved with the plan tool."
    }

    fn budget(&self) -> Budget {
        Budget::code()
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
        let _ = tools;
        Box::pin(async move { hub.run_plan_graph(job, prep, prompt, workflow).await })
    }
}

/// Coding lanes. `answer` and `tool_loop` stay on the host.
pub(crate) fn drivers() -> Vec<Arc<dyn TurnDriver>> {
    vec![
        Arc::new(ReadDriver),
        Arc::new(CodeDriver),
        Arc::new(ResearchDriver),
        Arc::new(PlanDriver),
    ]
}
