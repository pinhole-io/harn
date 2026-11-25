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

/// Tracks repeated tool failures inside one Act call.
#[derive(Default)]
pub(crate) struct FailureTracker {
    pub(crate) signatures: Vec<String>,
    pub(crate) stuck: bool,
}

impl FailureTracker {
    /// Record a failed tool. Returns true when the same failure repeats.
    pub(crate) fn note(&mut self, name: &str, error: &str, arguments: &str) -> bool {
        if error.is_empty() {
            return false;
        }
        let signature = format!("{name}:{error}:{:016x}", args_fingerprint(arguments));
        if self.signatures.iter().any(|seen| seen == &signature) {
            self.stuck = true;
            return true;
        }
        self.signatures.push(signature);
        false
    }
}

fn args_fingerprint(arguments: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    arguments.hash(&mut hasher);
    hasher.finish()
}

/// Tool-loop settings for one lane.
pub(crate) struct LoopLane {
    pub(crate) prompt: &'static str,
    /// Tool names to keep. Empty keeps the workflow tool set.
    pub(crate) allowlist: &'static [&'static str],
}

pub(crate) const TOOL_LOOP: LoopLane = LoopLane {
    prompt: "",
    allowlist: &[],
};

pub(crate) const CODE_LANE_PROMPT: &str = "Change the code the request needs. Run this project's tests before you say the work \
is done. If a test fails, fix the cause and run the tests again. Do not say the work is done \
without a passing test result from this turn.";

pub(crate) const CODE_LANE_NO_SHELL: &str = "Change the code the request needs. The shell tool is not on this turn. \
Do not call it. Make the edit, then stop calling tools. Say that tests were not run.";

const DRAFT_READ_TOOLS: &[&str] = &["read", "ls"];

/// Lanes that can split into a chunk. `answer` stays with the lead.
const WORK_LANES: &[&str] = &["read", "tool_loop", "code", "research", "plan_execute"];

fn work_lane(lane: &str) -> bool {
    WORK_LANES.contains(&lane)
}

impl TurnHub {
    /// Run triage, then the lane for the selected workflow.
    pub(in crate::turns) async fn run_control(
        self: &Arc<Self>,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        tools: &superglue::tools::ToolRegistry,
    ) -> Result<Finished, TurnStop> {
        let orchestrate =
            self.agent.swarm && self.coordination == crate::config::CoordinationMode::Orchestrate;
        let (decision, named_lane) = if self.drivers.len() == 1 {
            let decision = sole_driver_decision(&self.workflows, &self.drivers);
            let lane = decision.state.lane.clone();
            (decision, Some(lane))
        } else {
            let pick = self.choose_path(job, &job.prompt).await?;
            let named = pick.lane.clone();
            let allowed: Vec<&str> = self.drivers.iter().map(|driver| driver.id()).collect();
            let decision = triage(&self.workflows, Some(&pick), &allowed, &self.drivers);
            (decision, named)
        };
        if orchestrate && named_lane.as_deref().is_some_and(work_lane) {
            return crate::plugins::agents::run_orchestrate(self, job, prep, prompt, tools).await;
        }
        let quiet_tools;
        let tools = if orchestrate {
            quiet_tools = without_spawn_tools(tools).await;
            &quiet_tools
        } else {
            tools
        };
        {
            let previous = self.run_state.lock().await.take();
            let mut state = decision.state.clone();
            if let Some(previous) = previous {
                keep_unfinished_plan(previous, &mut state);
            }
            *self.run_state.lock().await = Some(state);
        }
        tracing::debug!(
            workflow = %decision.state.workflow_id,
            lane = %decision.state.lane,
            "control triage"
        );
        let driver = self
            .drivers
            .iter()
            .find(|driver| driver.id() == decision.state.lane)
            .cloned()
            .or_else(|| {
                self.drivers
                    .iter()
                    .find(|driver| driver.id() == "tool_loop")
                    .cloned()
            });
        let finished = match driver {
            Some(driver) => {
                driver
                    .run(self, job, prep, prompt, tools, &decision.workflow)
                    .await?
            }
            None => {
                self.act_tool_loop(job, prep, prompt, tools, &decision.workflow, TOOL_LOOP)
                    .await?
            }
        };
        let mut state = self.run_state.lock().await.take().unwrap_or(decision.state);
        let verify = self
            .verifiers
            .get(&state.verifier_id)
            .verify(&state, tools)
            .await;
        state.verified = verify.confidence > 0.0;
        state.verify_evidence = verify.evidence.clone();
        let finished = respond(finished, &state, &verify);
        state.pending_approval = None;
        state.failure_signatures.clear();
        if (state.step_idx as usize) < state.plan.len() {
            // The next turn continues this plan instead of drafting again.
            *self.run_state.lock().await = Some(state);
        } else {
            state.clear_finished();
            *self.run_state.lock().await = None;
        }
        Ok(finished)
    }

    /// Ask Jev which workflow and lane to use for this turn.
    async fn choose_path(&self, job: &Job, triage_text: &str) -> Result<ChooserPick, TurnStop> {
        let lanes: Vec<(&'static str, &'static str)> = self
            .drivers
            .iter()
            .map(|driver| (driver.id(), driver.chooser_line()))
            .collect();
        let reply = self
            .completer
            .choose(ChooseRequest {
                request: triage_text,
                workflows: &self.workflows,
                lanes: &lanes,
                cancel: job.cancel.clone(),
            })
            .await;
        match reply {
            Ok(pick) => Ok(pick),
            Err(CompleterError::Cancelled) => Err(TurnStop::Static(TURN_CANCELLED)),
            Err(error) => {
                tracing::warn!(error = %chooser_reason(&error), "chooser failed");
                Ok(ChooserPick {
                    workflow_id: None,
                    lane: None,
                })
            }
        }
    }

    pub(crate) async fn act_answer(
        &self,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        tools: &superglue::tools::ToolRegistry,
        workflow: &WorkflowSpec,
    ) -> Result<Finished, TurnStop> {
        let mut prompt = with_workflow_prompt(prompt, workflow);
        let (answer_tools, mcp_names) = answer_registry(tools).await;
        let names = answer_tools.list_specs().await;
        let has_plan = names.iter().any(|spec| spec.name == "plan");
        let has_skill = names.iter().any(|spec| spec.name == "skill");
        prompt
            .volatile
            .push(answer_lane_note(has_plan, has_skill, &mcp_names));
        let tracker = Arc::new(Mutex::new(FailureTracker::default()));
        let rounds = if has_plan || has_skill || !mcp_names.is_empty() {
            2
        } else {
            0
        };
        let tools = if rounds == 0 {
            superglue::tools::ToolRegistry::new()
        } else {
            answer_tools
        };
        self.drive_limited(
            job,
            prep,
            &prompt,
            &tools,
            super::ToolRoundLimit {
                max_tool_rounds: rounds,
                failures: tracker,
                answer_after_tool_cap: false,
            },
        )
        .await
    }

    pub(crate) async fn act_tool_loop(
        &self,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        tools: &superglue::tools::ToolRegistry,
        workflow: &WorkflowSpec,
        lane: LoopLane,
    ) -> Result<Finished, TurnStop> {
        let mut prompt = with_workflow_prompt(prompt, workflow);
        if !lane.prompt.is_empty() {
            prompt.volatile.push(lane.prompt.to_string());
        }
        let scoped = intersect_tools(tools, &workflow.tools).await;
        let scoped = if lane.allowlist.is_empty() {
            scoped
        } else {
            let names = lane
                .allowlist
                .iter()
                .map(|name| (*name).to_string())
                .collect::<Vec<_>>();
            intersect_tools(&scoped, &names).await
        };
        let rounds = workflow.max_rounds.max(1);
        let tracker = Arc::new(Mutex::new(FailureTracker::default()));
        let result = self
            .drive_limited(
                job,
                prep,
                &prompt,
                &scoped,
                super::ToolRoundLimit {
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

    pub(crate) async fn record_saved_plan(
        &self,
        tools: &superglue::tools::ToolRegistry,
        job: &Job,
        state: &mut RunState,
    ) {
        if state.plan.is_empty() {
            return;
        }
        let saved =
            saved_plan::save_drafted_plan(tools, &job.prompt, &state.plan, &state.success_criteria)
                .await;
        match saved {
            Ok(saved) => {
                if let Some(old) = state.saved_plan_id.clone()
                    && old != saved.public_id
                {
                    let _ = saved_plan::set_status(tools, &old, "abandoned").await;
                }
                if let Err(error) = saved_plan::set_status(tools, &saved.public_id, "active").await
                {
                    tracing::warn!(error = %error, "saved plan was not marked active");
                }
                state.saved_plan_id = Some(saved.public_id);
                state.saved_task_refs = saved.task_refs;
                state.saved_plan_error.clear();
            }
            Err(error) => {
                state.saved_plan_id = None;
                state.saved_task_refs.clear();
                state.saved_plan_error = error;
            }
        }
    }

    pub(crate) async fn draft_plan(
        &self,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        workflow: &WorkflowSpec,
    ) -> Result<Vec<Step>, TurnStop> {
        if !workflow.outline.is_empty() {
            return Ok(outline_steps(workflow));
        }
        let plan_prompt = draft_prompt(&workflow.prompt, &job.prompt);
        let mut messages = {
            let mut messages = prep.messages.clone();
            messages.push(TurnMessage {
                role: TurnRole::User,
                text: plan_prompt,
                images: Vec::new(),
            });
            messages
        };
        let source = if job.unattended {
            &self.unattended_tools
        } else {
            &self.tools
        };
        let tools = intersect_tools(source, DRAFT_READ_TOOLS).await;
        let tracker = Arc::new(Mutex::new(FailureTracker::default()));
        // The draft uses the turn round budget. A private cap can end the read
        // before the model can reply with the plan.
        let finished = self
            .drive_limited(
                job,
                &TurnPrep {
                    messages: messages.clone(),
                },
                prompt,
                &tools,
                super::ToolRoundLimit {
                    max_tool_rounds: workflow.max_rounds.max(1),
                    failures: Arc::clone(&tracker),
                    answer_after_tool_cap: true,
                },
            )
            .await?;
        if let Some(plan) = parse_plan(&finished.reply.text) {
            return Ok(plan);
        }
        messages.push(TurnMessage {
            role: TurnRole::Assistant,
            text: finished.reply.text.clone(),
            images: Vec::new(),
        });
        messages.push(TurnMessage {
            role: TurnRole::User,
            text: "That reply is not a plan. Reply with the JSON object only.".to_string(),
            images: Vec::new(),
        });
        let finished = self
            .drive_limited(
                job,
                &TurnPrep { messages },
                prompt,
                &tools,
                super::ToolRoundLimit {
                    max_tool_rounds: workflow.max_rounds.max(1),
                    failures: tracker,
                    answer_after_tool_cap: true,
                },
            )
            .await?;
        parse_plan(&finished.reply.text).ok_or(TurnStop::Static("invalid plan"))
    }

    pub(crate) async fn risk_gate(
        &self,
        job: &Job,
        step: &Step,
        state: &RunState,
    ) -> Result<GateOutcome, TurnStop> {
        let risk = effective_risk(step);
        match risk {
            Risk::Read => Ok(GateOutcome::Continue),
            Risk::Write if self.skip_approvals => Ok(GateOutcome::Continue),
            Risk::Write | Risk::Destructive => {
                if job.unattended {
                    return Ok(GateOutcome::Refuse(format!(
                        "step {} requires approval ({})",
                        step.id,
                        risk.as_str()
                    )));
                }
                let question = InputQuestion::Approval {
                    tool: format!("plan-step:{}", step.id),
                    resources: vec![format!("workflow://{}", state.workflow_id)],
                    detail: format!("Step {} ({}) : {}", step.id, risk.as_str(), step.intent),
                };
                {
                    let mut slot = self.run_state.lock().await;
                    if let Some(run) = slot.as_mut() {
                        run.pending_approval = Some(Pause {
                            command_id: job.command_id.clone(),
                            step_id: step.id.clone(),
                            risk,
                        });
                    }
                }
                let answer = match self.ask(question).await {
                    Ok(answer) => answer,
                    Err(_) => {
                        if let Some(run) = self.run_state.lock().await.as_mut() {
                            run.pending_approval = None;
                        }
                        return Err(TurnStop::Static("plan step approval unavailable"));
                    }
                };
                if let Some(run) = self.run_state.lock().await.as_mut() {
                    run.pending_approval = None;
                }
                match answer {
                    InputAnswer::Approval {
                        decision: ApprovalDecision::Allow,
                        ..
                    } => Ok(GateOutcome::Continue),
                    InputAnswer::Approval {
                        decision: ApprovalDecision::Deny,
                        ..
                    } => Ok(GateOutcome::Refuse(format!(
                        "user refused step {}",
                        step.id
                    ))),
                    _ => Err(TurnStop::Static("invalid plan step approval")),
                }
            }
        }
    }
}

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

pub(crate) fn with_workflow_prompt(prompt: &PromptBlocks, workflow: &WorkflowSpec) -> PromptBlocks {
    let mut volatile = prompt.volatile.clone();
    if !workflow.prompt.is_empty() {
        volatile.push(workflow.prompt.clone());
    }
    if !workflow.criteria.is_empty() {
        volatile.push(format!("Success criteria: {}", workflow.criteria));
    }
    PromptBlocks {
        cached: prompt.cached.clone(),
        volatile,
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
/// `plan` and `skill` stay. Client MCP tools stay too. They are not workspace
/// file tools. A chat turn still has to call the server the client attached.
fn client_tool(name: &str) -> bool {
    name.starts_with("mcp__") || name.starts_with("mancer_")
}

fn answer_keeps(name: &str) -> bool {
    name == "plan" || name == "skill" || client_tool(name)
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

fn answer_lane_note(has_plan: bool, has_skill: bool, mcp: &[String]) -> String {
    if mcp.is_empty() {
        return answer_lane_base(has_plan, has_skill);
    }
    let mut names = Vec::new();
    if has_plan {
        names.push("plan".to_string());
    }
    if has_skill {
        names.push("skill".to_string());
    }
    names.extend(mcp.iter().cloned());
    let listed = names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut note = format!(
        "This turn can answer with these tools: {listed}. \
Do not claim you opened a file, listed a directory, or ran a command."
    );
    if has_plan {
        note.push_str(" A plan id is real only when `plan` returns it. Do not invent one.");
    }
    if has_skill {
        note.push_str(
            " A Harn skill is saved only when `skill` returns ok. Do not write skill files by hand.",
        );
    }
    note
}

fn answer_lane_base(has_plan: bool, has_skill: bool) -> String {
    match (has_plan, has_skill) {
        (true, true) => "This turn can answer, save a plan, or manage a Harn skill. \
The tools are `plan` and `skill`. \
Do not claim you opened a file, listed a directory, or ran a command. \
A plan id is real only when `plan` returns it. Do not invent one. \
A Harn skill is saved only when `skill` returns ok. Do not write skill files by hand."
            .to_string(),
        (true, false) => "This turn can answer, and it can save a plan. The only tool is `plan`. \
Do not claim you opened a file, listed a directory, or ran a command. \
A plan id is real only when `plan` returns it. Do not invent one."
            .to_string(),
        (false, true) => {
            "This turn can answer, and it can manage a Harn skill. The only tool is `skill`. \
Do not claim you opened a file, listed a directory, or ran a command. \
A Harn skill is saved only when `skill` returns ok. Do not write skill files by hand."
                .to_string()
        }
        (false, false) => "No tools are available on this turn. Answer from knowledge only. \
Do not claim you opened a file or listed a directory. Do not write a tool call. \
Do not invent a saved plan id."
            .to_string(),
    }
}

fn draft_prompt(workflow_prompt: &str, request: &str) -> String {
    format!(
        "{workflow_prompt}\n\nRead each named file once with the read tool. \
Then stop calling tools and reply with JSON only. \
Write the steps this request needs. Use as many as the work needs, and no more. \
A step is one action. Do not pad the list to a count, and do not collapse the work to fit a count. \
When a file lists acceptance checks, the plan must meet each check. \
The checks are not a script for the steps. \
JSON shape: {{\"steps\":[{{\"id\":\"1\",\"intent\":\"...\",\
\"tools\":[\"read\"],\"expected\":\"...\",\"risk\":\"read|write|destructive\"}}]}}.\n\nRequest:\n{request}"
    )
}

async fn without_spawn_tools(
    source: &superglue::tools::ToolRegistry,
) -> superglue::tools::ToolRegistry {
    let dest = superglue::tools::ToolRegistry::new();
    for spec in source.list_specs().await {
        if spec.name == "agents" || spec.name == "manage_worktrees" {
            continue;
        }
        if let Ok((tool, policy)) = source.resolve_invocation(&spec.name).await {
            let _ = dest.register_with_policy(tool, policy).await;
        }
    }
    dest
}

pub(crate) async fn intersect_tools<N>(
    source: &superglue::tools::ToolRegistry,
    names: &[N],
) -> superglue::tools::ToolRegistry
where
    N: AsRef<str> + Sync,
{
    let dest = superglue::tools::ToolRegistry::new();
    let specs = source.list_specs().await;
    for spec in specs {
        if !names.is_empty() && !names.iter().any(|name| name.as_ref() == spec.name) {
            continue;
        }
        if let Ok((tool, policy)) = source.resolve_invocation(&spec.name).await {
            let _ = dest.register_with_policy(tool, policy).await;
        }
    }
    dest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turns::control::state::TaskType;

    #[test]
    fn draft_prompt_names_the_read_tool_and_acceptance_checks() {
        let text = draft_prompt("", "Plan the work in SPEC.md.");
        assert!(text.contains("read tool"));
        assert!(text.contains("stop calling tools"));
        assert!(text.contains("as many as the work needs"));
        assert!(text.contains("not a script for the steps"));
        assert!(!text.contains("3 to 8"));
        assert!(text.contains("Plan the work in SPEC.md."));
    }

    #[test]
    fn parse_plan_accepts_any_useful_length() {
        let one = r#"{"steps":[{"id":"1","intent":"read the spec","tools":["read"],"expected":"seen","risk":"read"}]}"#;
        assert_eq!(parse_plan(one).expect("one step").len(), 1);
        let mut steps = Vec::new();
        for id in 1..=9 {
            steps.push(format!(
                r#"{{"id":"{id}","intent":"step {id}","tools":["read"],"expected":"done","risk":"read"}}"#
            ));
        }
        let nine = format!(r#"{{"steps":[{}]}}"#, steps.join(","));
        assert_eq!(parse_plan(&nine).expect("nine steps").len(), 9);
        assert!(parse_plan(r#"{"steps":[]}"#).is_none());
    }

    #[test]
    fn parse_plan_keeps_a_short_plan_and_its_risk() {
        let one = parse_plan(r#"{"steps":[{"intent":"a","risk":"read"}]}"#).expect("one step");
        assert_eq!(one.len(), 1);
        let plan = parse_plan(
            r#"{"steps":[
            {"id":"1","intent":"a","tools":["read"],"expected":"x","risk":"read"},
            {"id":"2","intent":"b","tools":["read"],"expected":"y","risk":"read"},
            {"id":"3","intent":"c","tools":["write"],"expected":"z","risk":"write"}
            ]}"#,
        )
        .expect("plan");
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[2].risk, Risk::Write);
    }

    #[test]
    fn failure_tracker_detects_repeat() {
        let mut tracker = FailureTracker::default();
        assert!(!tracker.note("shell", "boom", r#"{"command":"ls"}"#));
        assert!(tracker.note("shell", "boom", r#"{"command":"ls"}"#));
        assert!(tracker.stuck);
    }

    #[test]
    fn failure_tracker_allows_different_arguments() {
        let mut tracker = FailureTracker::default();
        assert!(!tracker.note(
            "apply_patch",
            "patch hunk 1 in a.rs did not match",
            r#"{"patch":"one"}"#
        ));
        assert!(!tracker.note(
            "apply_patch",
            "patch hunk 1 in a.rs did not match",
            r#"{"patch":"two"}"#
        ));
        assert!(!tracker.stuck);
    }

    #[test]
    fn decide_continues_when_unchecked() {
        let mut state = RunState {
            workflow_id: "chat".to_string(),
            lane: "plan_execute".to_string(),
            task_type: TaskType::Chat,
            success_criteria: "x".to_string(),
            verifier_id: "unchecked".to_string(),
            plan: Vec::new(),
            step_idx: 0,
            retries: 0,
            failure_signatures: Vec::new(),
            budget: crate::turns::control::state::Budget::code(),
            pending_approval: None,
            notes: String::new(),
            verified: false,
            verify_evidence: String::new(),
            saved_plan_id: None,
            saved_task_refs: Vec::new(),
            saved_plan_error: String::new(),
        };
        let verify = VerifyResult {
            ok: true,
            evidence: "unchecked".to_string(),
            confidence: 0.0,
        };
        assert!(matches!(
            decide(&mut state, &verify, false),
            DecideAction::Continue
        ));
    }

    #[test]
    fn decide_escalates_after_a_retry_and_a_replan() {
        let mut state = RunState {
            workflow_id: "chat".to_string(),
            lane: "plan_execute".to_string(),
            task_type: TaskType::Chat,
            success_criteria: "x".to_string(),
            verifier_id: "tests".to_string(),
            plan: Vec::new(),
            step_idx: 0,
            retries: 0,
            failure_signatures: Vec::new(),
            budget: crate::turns::control::state::Budget::code(),
            pending_approval: None,
            notes: String::new(),
            verified: false,
            verify_evidence: String::new(),
            saved_plan_id: None,
            saved_task_refs: Vec::new(),
            saved_plan_error: String::new(),
        };
        let verify = VerifyResult {
            ok: false,
            evidence: "still wrong".to_string(),
            confidence: 1.0,
        };
        assert!(matches!(
            decide(&mut state, &verify, false),
            DecideAction::Retry
        ));
        assert!(matches!(
            decide(&mut state, &verify, false),
            DecideAction::Replan
        ));
        assert!(matches!(
            decide(&mut state, &verify, false),
            DecideAction::Escalate(_)
        ));
    }

    #[test]
    fn a_read_label_does_not_hide_a_shell_step() {
        let step = Step {
            id: "1".to_string(),
            intent: "run".to_string(),
            tools: vec!["shell".to_string()],
            expected: String::new(),
            risk: Risk::Read,
            status: crate::turns::control::state::StepStatus::Pending,
            result: String::new(),
        };
        assert_eq!(effective_risk(&step), Risk::Destructive);
    }

    #[test]
    fn unfinished_plan_is_kept_for_the_next_turn() {
        let mut next = RunState {
            workflow_id: "chat".to_string(),
            lane: "plan_execute".to_string(),
            task_type: TaskType::Chat,
            success_criteria: "new".to_string(),
            verifier_id: "unchecked".to_string(),
            plan: Vec::new(),
            step_idx: 0,
            retries: 4,
            failure_signatures: Vec::new(),
            budget: crate::turns::control::state::Budget::code(),
            pending_approval: None,
            notes: String::new(),
            verified: false,
            verify_evidence: String::new(),
            saved_plan_id: None,
            saved_task_refs: Vec::new(),
            saved_plan_error: String::new(),
        };
        let previous = RunState {
            plan: vec![Step {
                id: "2".to_string(),
                intent: "Write notes/step-2.txt with the text two.".to_string(),
                tools: vec!["write".to_string()],
                expected: "the file exists".to_string(),
                risk: Risk::Write,
                status: StepStatus::Pending,
                result: String::new(),
            }],
            step_idx: 0,
            saved_plan_id: Some("plan-1".to_string()),
            notes: "step 1 is done".to_string(),
            success_criteria: "both files exist".to_string(),
            budget: crate::turns::control::state::Budget {
                steps_left: 0,
                tokens_left: 1,
            },
            ..next.clone()
        };
        keep_unfinished_plan(previous, &mut next);
        assert_eq!(next.plan.len(), 1);
        assert_eq!(next.step_idx, 0);
        assert_eq!(next.budget.steps_left, 1);
        assert_eq!(next.saved_plan_id.as_deref(), Some("plan-1"));
        assert_eq!(next.notes, "step 1 is done");
    }

    #[test]
    fn answer_lane_names_mcp_tools() {
        let note = answer_lane_note(true, true, &["mancer_services".to_string()]);
        assert!(note.contains("`plan`"));
        assert!(note.contains("`skill`"));
        assert!(note.contains("`mancer_services`"));
        assert!(!note.contains("The tools are `plan` and `skill`."));
        let plain = answer_lane_note(true, true, &[]);
        assert!(plain.contains("The tools are `plan` and `skill`."));
    }

    struct NamedTool(&'static str);

    #[async_trait::async_trait]
    impl superglue::tools::Tool for NamedTool {
        fn spec(&self) -> superglue::tools::ToolSpec {
            superglue::tools::ToolSpec::new(self.0, serde_json::json!({}))
        }

        async fn call(
            &self,
            _arguments: serde_json::Value,
        ) -> Result<serde_json::Value, superglue::tools::ToolInvokeError> {
            Ok(serde_json::Value::Null)
        }
    }

    #[tokio::test]
    async fn answer_registry_keeps_mcp_tools() {
        let source = superglue::tools::ToolRegistry::new();
        for name in [
            "plan",
            "skill",
            "shell",
            "mancer_services",
            "mcp__other__ping",
        ] {
            source
                .register(std::sync::Arc::new(NamedTool(name)))
                .await
                .expect("register");
        }
        let (kept, mcp) = answer_registry(&source).await;
        let mut names = kept
            .list_specs()
            .await
            .into_iter()
            .map(|spec| spec.name)
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(
            names,
            vec![
                "mancer_services".to_string(),
                "mcp__other__ping".to_string(),
                "plan".to_string(),
                "skill".to_string(),
            ]
        );
        assert_eq!(
            mcp,
            vec![
                "mancer_services".to_string(),
                "mcp__other__ping".to_string(),
            ]
        );
        assert!(!answer_keeps("shell"));
        assert!(!answer_keeps("mcp"));
        assert!(!answer_keeps("mancer"));
    }
}
