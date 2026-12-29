//! Fixed control machine that runs every workflow.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::driver::{budget_for, task_for};
use super::saved_plan;
use super::state::{MAX_STEP_RETRIES, PLAN_STEP_CAP, Pause, Risk, RunState, Step, StepStatus};
use super::triage::{ChooserPick, TriageDecision, triage};
use super::verify::VerifyResult;
use super::workflow::WorkflowSpec;
use crate::plugins::user_input::{ApprovalDecision, InputAnswer, InputQuestion};
use crate::turns::completion::{ChooseRequest, CompleterError, PromptBlocks};
use crate::turns::hub::{Finished, Job, TurnHub, TurnStop};
use crate::turns::limits::TURN_CANCELLED;
use crate::turns::plugin::{TurnMessage, TurnPrep, TurnRole};

pub(crate) use jig::control::{
    FailureTracker, LoopLane, TOOL_LOOP, intersect_tools, with_workflow_prompt,
};

mod answer_plan;
mod control_gate;

#[cfg(test)]
use answer_plan::{answer_lane_note, draft_prompt};

pub(crate) const CODE_LANE_PROMPT: &str = "Change the code the request needs. Run this project's tests before you say the work \
is done. If a test fails, fix the cause and run the tests again. Do not say the work is done \
without a passing test result from this turn.";

pub(crate) const CODE_LANE_NO_SHELL: &str = "Change the code the request needs. The shell tool is not on this turn. \
Do not call it. Make the edit, then stop calling tools. Say that tests were not run.";

const DRAFT_READ_TOOLS: &[&str] = &["read", "ls"];

pub(crate) enum GateOutcome {
    Continue,
    Refuse(String),
}

fn effective_risk(step: &Step) -> Risk {
    let mut risk = step.risk;
    for tool in &step.tools {
        let tool_risk = match tool.as_str() {
            "read" | "ls" | "grep" | "process_list" | "process_status" | "ask_user" | "plan" => {
                Risk::Read
            }
            "delete" | "shell" | "process_start" | "process_stop" | "process_restart" => {
                Risk::Destructive
            }
            _ => Risk::Write,
        };
        risk = higher_risk(risk, tool_risk);
    }
    risk
}

fn higher_risk(left: Risk, right: Risk) -> Risk {
    match (left, right) {
        (Risk::Destructive, _) | (_, Risk::Destructive) => Risk::Destructive,
        (Risk::Write, _) | (_, Risk::Write) => Risk::Write,
        _ => Risk::Read,
    }
}

pub(crate) enum DecideAction {
    Continue,
    Retry,
    Replan,
    Escalate(String),
}

pub(crate) fn decide(state: &mut RunState, verify: &VerifyResult, stuck: bool) -> DecideAction {
    if stuck {
        return DecideAction::Escalate(format!(
            "Same tool failure twice at step {}.",
            state.step_idx + 1
        ));
    }
    if verify.ok || verify.confidence == 0.0 {
        state.retries = 0;
        return DecideAction::Continue;
    }
    if state.retries >= MAX_STEP_RETRIES {
        return DecideAction::Escalate(format!(
            "Verification failed after retries: {}",
            verify.evidence
        ));
    }
    if state.retries + 1 >= MAX_STEP_RETRIES {
        state.retries = state.retries.saturating_add(1);
        state.notes = verify.evidence.clone();
        return DecideAction::Replan;
    }
    state.retries += 1;
    state.notes = verify.evidence.clone();
    DecideAction::Retry
}

fn respond(finished: Finished, state: &RunState, verify: &VerifyResult) -> Finished {
    let _ = (state, verify);
    // Answer, tool-loop, and research keep the model text. Plan-execute already synthesizes.
    finished
}

fn sole_driver_decision(
    registry: &super::workflow::WorkflowRegistry,
    drivers: &[Arc<dyn super::TurnDriver>],
) -> TriageDecision {
    let workflow = registry.chat().clone();
    let lane = drivers
        .first()
        .map(|driver| driver.id())
        .unwrap_or("tool_loop")
        .to_string();
    let task_type = task_for(drivers, &lane, workflow.task_type);
    let budget = budget_for(drivers, &lane);
    TriageDecision {
        state: RunState {
            workflow_id: workflow.id.clone(),
            lane,
            task_type,
            success_criteria: workflow.criteria.clone(),
            verifier_id: workflow.verifier_id.clone(),
            plan: Vec::new(),
            step_idx: 0,
            retries: 0,
            failure_signatures: Vec::new(),
            budget,
            pending_approval: None,
            notes: String::new(),
            verified: false,
            verify_evidence: String::new(),
            saved_plan_id: None,
            saved_task_refs: Vec::new(),
            saved_plan_error: String::new(),
        },
        workflow,
    }
}

fn keep_unfinished_plan(previous: RunState, next: &mut RunState) {
    if previous.plan.is_empty() || previous.step_idx as usize >= previous.plan.len() {
        return;
    }
    let remaining = previous.plan.len() - previous.step_idx as usize;
    next.plan = previous.plan;
    next.step_idx = previous.step_idx;
    next.retries = 0;
    next.saved_plan_id = previous.saved_plan_id;
    next.saved_task_refs = previous.saved_task_refs;
    next.saved_plan_error = previous.saved_plan_error;
    next.notes = previous.notes;
    next.success_criteria = previous.success_criteria;
    next.budget.steps_left = remaining as u32;
}

pub(crate) fn synthesize_plan(state: &RunState) -> String {
    let mut out = String::from("Plan summary:\n");
    for step in &state.plan {
        out.push_str(&format!(
            "- {} [{}]: {}\n",
            step.id,
            match step.status {
                StepStatus::Pending => "pending",
                StepStatus::Running => "running",
                StepStatus::Done => "done",
                StepStatus::Failed => "failed",
            },
            step.intent
        ));
    }
    if state.verify_evidence.is_empty() {
        out.push_str("Verification: unchecked.\n");
    } else {
        out.push_str("Verification: ");
        out.push_str(&state.verify_evidence);
        out.push('\n');
    }
    if let Some(id) = &state.saved_plan_id {
        out.push_str("Saved plan: ");
        out.push_str(id);
        out.push('\n');
    } else if !state.saved_plan_error.is_empty() {
        out.push_str("Saved plan: not stored (");
        out.push_str(&state.saved_plan_error);
        out.push_str(").\n");
    }
    out
}

fn chooser_reason(error: &CompleterError) -> String {
    match error {
        CompleterError::Cancelled => "cancelled".to_string(),
        CompleterError::Credentials(reason)
        | CompleterError::Failed(reason)
        | CompleterError::Plugin(reason) => reason.clone(),
    }
}

pub(crate) fn step_prompt(
    prompt: &PromptBlocks,
    workflow: &WorkflowSpec,
    state: &RunState,
    step: &Step,
) -> PromptBlocks {
    let mut prompt = with_workflow_prompt(prompt, workflow);
    prompt.volatile.push(format!(
        "Execute one plan step.\nIntent: {}\nExpected: {}\nSuccess criteria: {}\nNotes: {}",
        step.intent, step.expected, state.success_criteria, state.notes
    ));
    prompt
}

pub(crate) fn with_step_user(prep: &TurnPrep, step: &Step) -> TurnPrep {
    let mut messages = prep.messages.clone();
    messages.push(TurnMessage {
        role: TurnRole::User,
        text: format!(
            "Perform step {}: {}.\nExpected observation: {}",
            step.id, step.intent, step.expected
        ),
        images: Vec::new(),
    });
    TurnPrep { messages }
}

fn outline_steps(workflow: &WorkflowSpec) -> Vec<Step> {
    workflow
        .outline
        .iter()
        .enumerate()
        .map(|(index, intent)| Step {
            id: (index + 1).to_string(),
            intent: intent.clone(),
            tools: workflow.tools.clone(),
            expected: workflow.criteria.clone(),
            risk: Risk::Write,
            status: StepStatus::Pending,
            result: String::new(),
        })
        .collect()
}

fn parse_plan(text: &str) -> Option<Vec<Step>> {
    let trimmed = text.trim();
    let value = if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        value
    } else {
        let start = trimmed.find('{')?;
        let end = trimmed.rfind('}')?;
        if end < start {
            return None;
        }
        serde_json::from_str(&trimmed[start..=end]).ok()?
    };
    let steps = value.get("steps")?.as_array()?;
    if steps.is_empty() || steps.len() > PLAN_STEP_CAP {
        return None;
    }
    let mut out = Vec::with_capacity(steps.len());
    for (index, step) in steps.iter().enumerate() {
        let intent = step.get("intent")?.as_str()?.to_string();
        let id = step
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or(&(index + 1).to_string())
            .to_string();
        let tools = step
            .get("tools")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let expected = step
            .get("expected")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let risk = Risk::parse(step.get("risk").and_then(|v| v.as_str()).unwrap_or("write"));
        out.push(Step {
            id,
            intent,
            tools,
            expected,
            risk,
            status: StepStatus::Pending,
            result: String::new(),
        });
    }
    Some(out)
}

/// Tools the answer lane may call.
///
/// `plan`, `skill`, and the lead sub-agent tools stay. Client MCP tools stay
/// too. They are not workspace file tools. A child registry never contains
/// `agents` or `dispatch`, so this filter cannot give those tools to a child.
pub(crate) fn client_tool(name: &str) -> bool {
    name.starts_with("mcp__") || name.starts_with("mancer_")
}

fn answer_keeps(name: &str) -> bool {
    name == "plan"
        || name == "skill"
        || name == "agents"
        || name == "dispatch"
        || name == "schedules"
        || client_tool(name)
}

async fn answer_registry(
    source: &superglue::tools::ToolRegistry,
) -> (superglue::tools::ToolRegistry, Vec<String>) {
    let dest = superglue::tools::ToolRegistry::new();
    let mut mcp = Vec::new();
    for spec in source.list_specs().await {
        if !answer_keeps(&spec.name) {
            continue;
        }
        if client_tool(&spec.name) {
            mcp.push(spec.name.clone());
        }
        if let Ok((tool, policy)) = source.resolve_invocation(&spec.name).await {
            let _ = dest.register_with_policy(tool, policy).await;
        }
    }
    mcp.sort();
    (dest, mcp)
}

#[cfg(test)]
mod tests;
