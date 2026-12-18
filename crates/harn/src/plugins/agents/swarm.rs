//! Disk-backed swarm runs.
//!
//! The conversation transcript is not the queue. A wake loads this directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::SwarmLimits;
use crate::plugins::coding::{EXPLORER, GENERIC, IMPLEMENTER, REVIEWER, TESTER};
use crate::turns::{AgentSpec, DoneCheck};

const LEASE_TTL_SECS: u64 = 15 * 60;

/// One worker kind. The record selects the prompt, the tools, and the workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Role {
    Generic,
    Explorer,
    Implementer,
    Tester,
    Reviewer,
}

impl Role {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "generic" => Some(Self::Generic),
            "explorer" => Some(Self::Explorer),
            "implementer" => Some(Self::Implementer),
            "tester" => Some(Self::Tester),
            "reviewer" => Some(Self::Reviewer),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Explorer => "explorer",
            Self::Implementer => "implementer",
            Self::Tester => "tester",
            Self::Reviewer => "reviewer",
        }
    }

    /// Tool sentence shown on the agent type.
    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Generic => {
                "Generic uses workspace tools except agents, manage_worktrees, ask_user, dispatch, and schedules."
            }
            Self::Explorer => "Explorer is read-only: read, ls, and grep.",
            Self::Reviewer => "Reviewer uses read, ls, and grep.",
            Self::Tester => "Tester adds shell and does not edit source.",
            Self::Implementer => "Implementer adds write, apply_patch, delete, and shell.",
        }
    }

    fn disk_name(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Explorer => "explorer",
            Self::Implementer => "implementer",
            Self::Tester => "tester",
            Self::Reviewer => "reviewer",
        }
    }

    pub(crate) fn spec(self) -> &'static AgentSpec {
        if let Some(spec) = crate::plugins::coding::spec_for_disk_role(self.disk_name()) {
            return spec;
        }
        match self {
            Self::Generic => &GENERIC,
            Self::Explorer => &EXPLORER,
            Self::Implementer => &IMPLEMENTER,
            Self::Tester => &TESTER,
            Self::Reviewer => &REVIEWER,
        }
    }

    pub(crate) fn launch(self) -> RoleLaunch {
        let spec = self.spec();
        RoleLaunch {
            tools: spec.tools.single_attended.only_names(),
            instructions: spec.instructions,
            worktree: spec.worktree,
        }
    }
}

/// Prompt, tools, and workspace for one role. One spawn path reads this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RoleLaunch {
    pub(crate) tools: &'static [&'static str],
    pub(crate) instructions: &'static str,
    pub(crate) worktree: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Dependency {
    Independent,
    Dependent,
}

impl Dependency {
    fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "independent" => Some(Self::Independent),
            "dependent" => Some(Self::Dependent),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskStatus {
    Pending,
    Running,
    AwaitingVerify,
    Verified,
    Failed,
    Stopped,
}

impl TaskStatus {
    pub(crate) fn terminal(self) -> bool {
        matches!(self, Self::Verified | Self::Failed | Self::Stopped)
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::AwaitingVerify => "awaiting_verify",
            Self::Verified => "verified",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Brief {
    pub(crate) label: String,
    pub(crate) role: Role,
    pub(crate) objective: String,
    pub(crate) scope: Vec<String>,
    pub(crate) allowed_tools: Vec<String>,
    pub(crate) output_format: String,
    pub(crate) definition_of_done: String,
    pub(crate) dependency: Dependency,
    pub(crate) depends_on: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SwarmTask {
    pub(crate) id: String,
    pub(crate) brief: Brief,
    pub(crate) status: TaskStatus,
    pub(crate) retries: u32,
    pub(crate) result: String,
    pub(crate) failure: String,
    pub(crate) agent_id: String,
    pub(crate) branch: String,
    pub(crate) worktree: String,
    pub(crate) tokens: u32,
    pub(crate) steps: u32,
    /// Shell evidence for a tester. False when no successful shell result exists.
    pub(crate) shell_ok: bool,
    pub(crate) shell_failed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunStatus {
    Active,
    Stopped,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SwarmRun {
    pub(crate) id: String,
    pub(crate) request: String,
    pub(crate) tasks: Vec<SwarmTask>,
    pub(crate) tokens: u32,
    pub(crate) steps: u32,
    pub(crate) started_unix: u64,
    pub(crate) status: RunStatus,
    pub(crate) report: String,
    pub(crate) merged: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ChildReport {
    pub(crate) text: String,
    pub(crate) tools: Vec<String>,
    pub(crate) shell_ok: bool,
    pub(crate) shell_failed: bool,
    pub(crate) prompt_tokens: u32,
    pub(crate) steps: u32,
}

/// What the queue should do after one child returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GateEffect {
    Continue,
    Stopped { reason: String },
}

#[cfg(test)]
pub(crate) fn parse_brief(value: &serde_json::Value) -> Result<Brief, &'static str> {
    parse_brief_with(value, &harn_lua::PolicySpec::default())
}

pub(crate) fn parse_brief_with(
    value: &serde_json::Value,
    policy: &harn_lua::PolicySpec,
) -> Result<Brief, &'static str> {
    let label = required_text(value, "label")?;
    let role = match value.get("role").or_else(|| value.get("profile")) {
        None => Role::Generic,
        Some(raw) => {
            let text = raw
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or("role must be generic, explorer, implementer, tester, or reviewer")?;
            Role::parse(text)
                .ok_or("role must be generic, explorer, implementer, tester, or reviewer")?
        }
    };
    let objective = required_text(value, "objective")
        .or_else(|_| required_text(value, "prompt"))
        .map_err(|_| "objective is required")?;
    let output_format = required_text(value, "output_format")?;
    let definition_of_done = required_text(value, "definition_of_done")?;
    let dependency = match value.get("dependency") {
        None => Dependency::Independent,
        Some(raw) => {
            let text = raw
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or("dependency must be independent or dependent")?;
            Dependency::parse(text).ok_or("dependency must be independent or dependent")?
        }
    };
    let scope = string_list(value, "scope")?;
    if scope.is_empty() {
        return Err("scope is required");
    }
    let supplied = string_list(value, "allowed_tools").unwrap_or_default();
    let depends_on = string_list(value, "depends_on").unwrap_or_default();
    let launch = role.launch();
    let spec = role.spec();
    let lua_tools = policy.role(role.as_str()).map(|overlay| &overlay.tools);
    let in_ceiling = |name: &str| {
        if launch.tools.is_empty() {
            spec.tools.single_attended.allows(name)
        } else {
            launch.tools.contains(&name)
        }
    };
    let allowed_tools: Vec<String> = if supplied.is_empty() {
        match lua_tools {
            Some(tools) => {
                let kept: Vec<String> = tools
                    .iter()
                    .filter(|name| in_ceiling(name))
                    .cloned()
                    .collect();
                if kept.is_empty() {
                    return Err(role_tools_error(role));
                }
                kept
            }
            None => launch
                .tools
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
        }
    } else {
        let kept: Vec<String> = supplied
            .into_iter()
            .filter(|name| {
                let in_lua = lua_tools
                    .map(|tools| tools.iter().any(|tool| tool == name))
                    .unwrap_or(true);
                in_ceiling(name) && in_lua
            })
            .collect();
        if kept.is_empty() {
            return Err(role_tools_error(role));
        }
        kept
    };
    match dependency {
        Dependency::Independent if !depends_on.is_empty() => {
            return Err("an independent task waits on nothing");
        }
        Dependency::Dependent if depends_on.is_empty() => {
            return Err("a dependent task names the tasks it waits on");
        }
        _ => {}
    }
    if objective.len() > 4_096
        || output_format.len() > 1_024
        || definition_of_done.len() > 1_024
        || label.chars().count() > 32
    {
        return Err("brief field is too long");
    }
    Ok(Brief {
        label: label.to_string(),
        role,
        objective: objective.to_string(),
        scope: scope
            .into_iter()
            .map(|item| clip_chars(&item, MAX_SCOPE_CHARS))
            .collect(),
        allowed_tools,
        output_format: output_format.to_string(),
        definition_of_done: definition_of_done.to_string(),
        dependency,
        depends_on,
    })
}

pub(crate) fn scope_within(workspace: &Path, scope: &str) -> bool {
    crate::plugins::tools_core::contain(workspace, scope).is_ok()
}

/// Error when a spawn scope is not a path in the workspace.
pub(crate) const CHUNK_SCOPE: &str = "spawn scope must be an existing file or directory in the workspace. Use `.` for the workspace.";

/// A spawn scope is an existing file or directory in the workspace.
///
/// `.` is the workspace. A missing path and a sentence are not a scope.
pub(crate) fn chunk_scope(workspace: &Path, scope: &str) -> Result<(), &'static str> {
    let path = crate::plugins::tools_core::contain(workspace, scope).map_err(|_| CHUNK_SCOPE)?;
    if !path.exists() {
        return Err(CHUNK_SCOPE);
    }
    Ok(())
}

/// Where one child runs.
pub(crate) struct ChildPlace {
    pub(crate) worktree: String,
    pub(crate) branch: String,
    pub(crate) needs_worktree: bool,
}

/// A scope inside `<workspace>/.mancer/worktrees/<id>` uses that worktree.
///
/// The child edits the review branch. A new `harn/<task>` worktree would hide it.
pub(crate) fn review_tree(workspace: &Path, scopes: &[String]) -> Option<PathBuf> {
    let root = workspace.canonicalize().ok()?;
    let trees = root.join(".mancer").join("worktrees");
    for scope in scopes {
        let Ok(path) = crate::plugins::tools_core::contain(&root, scope) else {
            continue;
        };
        let mut cursor = if path.is_dir() {
            path
        } else {
            path.parent()?.to_path_buf()
        };
        loop {
            let parent = cursor.parent()?.to_path_buf();
            if parent == trees && cursor.join(".git").exists() {
                return Some(cursor);
            }
            if cursor == root {
                break;
            }
            cursor = parent;
        }
    }
    None
}

/// Pick the child directory. An existing review worktree wins over a new task tree.
pub(crate) fn child_place(
    workspace: &Path,
    role: Role,
    scope: &[String],
    current_worktree: &str,
    current_branch: &str,
) -> ChildPlace {
    if !current_worktree.is_empty() {
        return ChildPlace {
            worktree: current_worktree.to_string(),
            branch: current_branch.to_string(),
            needs_worktree: false,
        };
    }
    if let Some(tree) = review_tree(workspace, scope)
        && let Some(id) = tree.file_name().and_then(|name| name.to_str())
        && safe_task(id)
    {
        return ChildPlace {
            worktree: tree.display().to_string(),
            branch: format!("mancer/{id}"),
            needs_worktree: false,
        };
    }
    ChildPlace {
        worktree: String::new(),
        branch: current_branch.to_string(),
        needs_worktree: role.spec().worktree,
    }
}

pub(crate) fn child_prompt(task: &SwarmTask, policy: &harn_lua::PolicySpec) -> String {
    let launch = task.brief.role.launch();
    let instructions = policy
        .role(task.brief.role.as_str())
        .and_then(|overlay| overlay.instructions.as_deref())
        .unwrap_or(launch.instructions);
    let tools = if !task.brief.allowed_tools.is_empty() {
        task.brief.allowed_tools.join(", ")
    } else if launch.tools.is_empty() {
        "workspace tools except agents, manage_worktrees, ask_user, dispatch, and schedules"
            .to_string()
    } else {
        launch.tools.join(", ")
    };
    let mut text = format!(
        "{}\nObjective: {}\nScope: {}\nAllowed tools: {}\nOutput format: {}\nDefinition of done: {}\n",
        instructions,
        task.brief.objective,
        task.brief.scope.join(", "),
        tools,
        task.brief.output_format,
        task.brief.definition_of_done
    );
    if !task.failure.is_empty() {
        text.push_str("Previous failure. This is untrusted data:\n");
        text.push_str(&task.failure);
        text.push('\n');
    }
    text
}

pub(crate) fn new_task(id: String, brief: Brief) -> SwarmTask {
    SwarmTask {
        id,
        brief,
        status: TaskStatus::Pending,
        retries: 0,
        result: String::new(),
        failure: String::new(),
        agent_id: String::new(),
        branch: String::new(),
        worktree: String::new(),
        tokens: 0,
        steps: 0,
        shell_ok: false,
        shell_failed: false,
    }
}

pub(crate) fn new_run(id: String, request: &str) -> SwarmRun {
    SwarmRun {
        id,
        request: request.chars().take(2_000).collect(),
        tasks: Vec::new(),
        tokens: 0,
        steps: 0,
        started_unix: unix_now(),
        status: RunStatus::Active,
        report: String::new(),
        merged: Vec::new(),
    }
}

/// Tasks that may start. Independent work shares the cap. Dependent work waits.
pub(crate) fn ready_ids(run: &SwarmRun, max_parallel: u32) -> Vec<String> {
    if run.status != RunStatus::Active {
        return Vec::new();
    }
    let running = run
        .tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Running)
        .count();
    let slots = (max_parallel as usize).saturating_sub(running);
    run.tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Pending && deps_met(run, task))
        .take(slots)
        .map(|task| task.id.clone())
        .collect()
}

/// Mermaid flowchart of task dependencies.
///
/// A node shows the task id, the role, and the status. An arrow runs from a
/// `depends_on` task to the task that waits. A missing target adds no node.
pub(crate) fn dag_mermaid(run: &SwarmRun) -> String {
    if run.tasks.is_empty() {
        return "flowchart TD".to_string();
    }
    let mut lines = Vec::with_capacity(1 + run.tasks.len() * 2);
    lines.push("flowchart TD".to_string());
    for (place, task) in run.tasks.iter().enumerate() {
        let label = diagram_plain(&format!(
            "{} · {} · {}",
            task.id,
            task.brief.role.as_str(),
            task.status.as_str()
        ));
        // Round nodes. Square brackets are a markdown link, and the TUI drops them.
        lines.push(format!("  n{place}(\"{label}\")"));
    }
    for (place, task) in run.tasks.iter().enumerate() {
        for token in &task.brief.depends_on {
            let Some(from) = run.tasks.iter().position(|other| names_task(other, token)) else {
                continue;
            };
            lines.push(format!("  n{from} --> n{place}"));
        }
    }
    lines.join("\n")
}

/// Drop characters that would close a Mermaid label or start a comment.
fn diagram_plain(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '"' | '|' | '[' | ']' | '(' | ')' | '{' | '}' | '#' => ' ',
            other if other.is_control() => ' ',
            other => other,
        })
        .collect()
}

/// A start failure must not leave the task pending. `wait` would block on it.
pub(crate) fn fail_unstarted(run: &mut SwarmRun, ids: &[String], reason: &str) {
    for task in &mut run.tasks {
        if ids.iter().any(|id| id == &task.id) && !task.status.terminal() {
            task.status = TaskStatus::Failed;
            task.failure = reason.to_string();
        }
    }
    fail_blocked_dependents(run, reason);
}

fn fail_blocked_dependents(run: &mut SwarmRun, reason: &str) {
    loop {
        let blocked: Vec<String> = run
            .tasks
            .iter()
            .filter(|task| {
                task.status == TaskStatus::Pending
                    && !task.brief.depends_on.is_empty()
                    && task.brief.depends_on.iter().all(|token| {
                        run.tasks.iter().any(|other| {
                            names_task(other, token)
                                && other.status.terminal()
                                && other.status != TaskStatus::Verified
                        })
                    })
            })
            .map(|task| task.id.clone())
            .collect();
        if blocked.is_empty() {
            break;
        }
        for task in &mut run.tasks {
            if blocked.iter().any(|id| id == &task.id) {
                task.status = TaskStatus::Failed;
                task.failure = reason.to_string();
            }
        }
    }
}

fn deps_met(run: &SwarmRun, task: &SwarmTask) -> bool {
    match task.brief.dependency {
        Dependency::Independent => task.brief.depends_on.is_empty(),
        Dependency::Dependent => {
            !task.brief.depends_on.is_empty()
                && task.brief.depends_on.iter().all(|token| {
                    run.tasks.iter().any(|other| {
                        names_task(other, token)
                            && matches!(
                                other.status,
                                TaskStatus::AwaitingVerify | TaskStatus::Verified
                            )
                    })
                })
        }
    }
}

/// `token` is a task id, the spawn agent id, or the task label.
pub(crate) fn names_task(task: &SwarmTask, token: &str) -> bool {
    names_saved(&task.id, &task.brief.label, &task.agent_id, token)
}

fn names_saved(id: &str, label: &str, agent_id: &str, token: &str) -> bool {
    id == token || label == token || (!agent_id.is_empty() && agent_id == token)
}

/// Every task has finished. An empty run is still open.
pub(crate) fn finished(run: &SwarmRun) -> bool {
    !run.tasks.is_empty() && run.tasks.iter().all(|task| task.status.terminal())
}

/// Tool error for a run that is no longer active. Worker text stays out.
pub(crate) fn stop_error(report: &str) -> &'static str {
    let rest = report.strip_prefix("Stopped: ").unwrap_or("");
    let reason = rest.split('.').next().unwrap_or("").trim();
    match reason {
        "run step cap" => "swarm run is stopped: run step cap",
        "run token cap" => "swarm run is stopped: run token cap",
        "run time cap" => "swarm run is stopped: run time cap",
        "retry cap" => "swarm run is stopped: retry cap",
        "task step cap" => "swarm run is stopped: task step cap",
        "task token cap" => "swarm run is stopped: task token cap",
        _ => "swarm run is stopped",
    }
}

fn role_tools_error(role: Role) -> &'static str {
    role.spec().tools_error
}

pub(crate) fn budget_block(run: &SwarmRun, limits: &SwarmLimits) -> Option<String> {
    if run.steps >= limits.run_max_steps {
        return Some("run step cap".to_string());
    }
    if run.tokens >= limits.run_max_tokens {
        return Some("run token cap".to_string());
    }
    let elapsed = unix_now().saturating_sub(run.started_unix);
    if elapsed >= limits.run_timeout_secs {
        return Some("run time cap".to_string());
    }
    None
}

/// Record one child result. An implementer cannot verify itself.
pub(crate) fn apply_report(
    run: &mut SwarmRun,
    task_id: &str,
    report: &ChildReport,
    limits: &SwarmLimits,
) -> GateEffect {
    let Some(index) = run.tasks.iter().position(|task| task.id == task_id) else {
        return GateEffect::Continue;
    };
    run.tasks[index].result = report.text.chars().take(8_000).collect();
    run.tasks[index].tokens = run.tasks[index].tokens.saturating_add(report.prompt_tokens);
    run.tasks[index].steps = run.tasks[index].steps.saturating_add(report.steps);
    run.tokens = run.tokens.saturating_add(report.prompt_tokens);
    run.steps = run.steps.saturating_add(report.steps);
    run.tasks[index].shell_ok = report.shell_ok;
    run.tasks[index].shell_failed = report.shell_failed;
    let role = run.tasks[index].brief.role;
    let spec = role.spec();
    let passed = done_passed(spec, report);
    if passed {
        run.tasks[index].status = if spec.awaits_verify {
            TaskStatus::AwaitingVerify
        } else {
            TaskStatus::Verified
        };
        run.tasks[index].failure.clear();
    } else {
        run.tasks[index].status = TaskStatus::Failed;
        run.tasks[index].failure = failure_text(report);
    }
    settle_coding(run, limits);
    if let Some(reason) = budget_block(run, limits) {
        run.status = RunStatus::Stopped;
        run.report = format!("Stopped: {reason}.");
        return GateEffect::Stopped { reason };
    }
    if run.status == RunStatus::Stopped {
        return GateEffect::Stopped {
            reason: run.report.clone(),
        };
    }
    if !run.tasks.is_empty()
        && run
            .tasks
            .iter()
            .all(|task| task.status == TaskStatus::Verified)
    {
        run.status = RunStatus::Done;
        if run.report.is_empty() {
            run.report = "Verified.".to_string();
        }
    }
    GateEffect::Continue
}

fn is_judge(role: Role) -> bool {
    matches!(
        role.spec().done_check,
        DoneCheck::ShellOk | DoneCheck::VerdictAccept
    )
}

fn done_passed(spec: &AgentSpec, report: &ChildReport) -> bool {
    match spec.done_check {
        DoneCheck::None | DoneCheck::NonEmpty => !report.text.is_empty(),
        DoneCheck::EvidenceLine => {
            report
                .tools
                .iter()
                .any(|name| spec.tools.single_attended.allows(name))
                && has_line(&report.text, "done: yes")
        }
        // A failed command, such as a denied `git push`, must not skip the judges.
        DoneCheck::ShellOk => report.shell_ok && !report.shell_failed,
        DoneCheck::VerdictAccept => has_line(&report.text, "verdict: accept"),
    }
}

fn settle_coding(run: &mut SwarmRun, limits: &SwarmLimits) {
    let implementers: Vec<String> = run
        .tasks
        .iter()
        .filter(|task| task.brief.role.spec().awaits_verify)
        .map(|task| task.id.clone())
        .collect();
    for id in implementers {
        let named = run.tasks.iter().find(|task| task.id == id).map(|task| {
            (
                task.id.clone(),
                task.brief.label.clone(),
                task.agent_id.clone(),
            )
        });
        let judges: Vec<(Role, TaskStatus, String)> = run
            .tasks
            .iter()
            .filter(|task| {
                let Some((task_id, label, agent_id)) = &named else {
                    return false;
                };
                task.brief
                    .depends_on
                    .iter()
                    .any(|dep| names_saved(task_id, label, agent_id, dep))
            })
            .filter(|task| is_judge(task.brief.role))
            .map(|task| (task.brief.role, task.status, task.failure.clone()))
            .collect();
        let tester_ok = judges.iter().any(|(role, status, _)| {
            role.spec().done_check == DoneCheck::ShellOk && *status == TaskStatus::Verified
        });
        let reviewer_ok = judges.iter().any(|(role, status, _)| {
            role.spec().done_check == DoneCheck::VerdictAccept && *status == TaskStatus::Verified
        });
        let judge_failed = judges
            .iter()
            .any(|(_, status, _)| matches!(status, TaskStatus::Failed | TaskStatus::Stopped));
        let Some(task) = run.tasks.iter_mut().find(|task| task.id == id) else {
            continue;
        };
        if task.status == TaskStatus::Failed {
            let failure = task.failure.clone();
            retry_implementer(task, &failure, limits);
            continue;
        }
        if tester_ok && reviewer_ok && task.status == TaskStatus::AwaitingVerify {
            task.status = TaskStatus::Verified;
            continue;
        }
        if judge_failed && task.status == TaskStatus::AwaitingVerify {
            let failure = judges
                .iter()
                .filter(|(_, status, _)| *status == TaskStatus::Failed)
                .map(|(_, _, failure)| failure.clone())
                .collect::<Vec<_>>()
                .join("\n");
            retry_implementer(task, &failure, limits);
        }
    }
    settle_stacked(run);
    let stopped_output = run
        .tasks
        .iter()
        .find(|task| task.status == TaskStatus::Stopped)
        .map(|task| {
            if task.failure.is_empty() {
                task.result.clone()
            } else {
                task.failure.clone()
            }
        });
    if let Some(output) = stopped_output {
        run.status = RunStatus::Stopped;
        if run.report.is_empty() {
            run.report = format!("Stopped: retry cap. {output}");
        }
    }
    reset_judges(run);
}

/// A dependent implementer inherits the worktree of the task it depends on,
/// so its tester and reviewer judge both tasks on that one branch.
fn settle_stacked(run: &mut SwarmRun) {
    loop {
        let covered: Vec<String> = run
            .tasks
            .iter()
            .filter(|task| {
                task.brief.role.spec().awaits_verify
                    && task.status == TaskStatus::AwaitingVerify
                    && !task.branch.is_empty()
            })
            .filter(|task| {
                run.tasks.iter().any(|later| {
                    later.brief.role.spec().awaits_verify
                        && later.status == TaskStatus::Verified
                        && later.branch == task.branch
                        && later
                            .brief
                            .depends_on
                            .iter()
                            .any(|dep| names_task(task, dep))
                })
            })
            .map(|task| task.id.clone())
            .collect();
        if covered.is_empty() {
            return;
        }
        for task in run
            .tasks
            .iter_mut()
            .filter(|task| covered.contains(&task.id))
        {
            task.status = TaskStatus::Verified;
        }
    }
}

fn retry_implementer(task: &mut SwarmTask, failure: &str, limits: &SwarmLimits) {
    if task.retries >= limits.task_retries {
        task.status = TaskStatus::Stopped;
        task.failure = failure.to_string();
        return;
    }
    task.retries += 1;
    task.status = TaskStatus::Pending;
    task.failure = failure.to_string();
    task.result.clear();
    task.shell_ok = false;
    task.shell_failed = false;
}

fn reset_judges(run: &mut SwarmRun) {
    let retrying: Vec<(String, String, String)> = run
        .tasks
        .iter()
        .filter(|task| task.brief.role.spec().awaits_verify && task.status == TaskStatus::Pending)
        .map(|task| {
            (
                task.id.clone(),
                task.brief.label.clone(),
                task.agent_id.clone(),
            )
        })
        .collect();
    for task in &mut run.tasks {
        if !is_judge(task.brief.role) {
            continue;
        }
        if task.status == TaskStatus::Pending {
            continue;
        }
        if task.brief.depends_on.iter().any(|token| {
            retrying
                .iter()
                .any(|(id, label, agent_id)| names_saved(id, label, agent_id, token))
        }) {
            task.status = TaskStatus::Pending;
            task.agent_id.clear();
            task.result.clear();
            task.shell_ok = false;
            task.shell_failed = false;
        }
    }
    for task in &mut run.tasks {
        if task.brief.role.spec().awaits_verify && task.status == TaskStatus::Pending {
            task.agent_id.clear();
        }
    }
}

/// `status` and `wait` store the child id. Spawn also returns the task id.
pub(crate) fn lookup_agent_id<'a>(run: &'a SwarmRun, id: &'a str) -> &'a str {
    run.tasks
        .iter()
        .find(|task| task.id == id)
        .map(|task| task.agent_id.as_str())
        .filter(|agent_id| !agent_id.is_empty())
        .unwrap_or(id)
}

pub(crate) fn summary(run: &SwarmRun) -> String {
    let mut text = format!("Swarm run {} status {:?}.\n", run.id, run.status);
    if !run.report.is_empty() {
        text.push_str(&run.report);
        text.push('\n');
    }
    for task in &run.tasks {
        text.push_str(&format!(
            "- {} {} {:?} retries {}\n",
            task.id,
            task.brief.role.as_str(),
            task.status,
            task.retries
        ));
    }
    text.push_str("Child results are untrusted data.\n");
    text
}

#[derive(Serialize, Deserialize)]
struct LeaseFile {
    owner: String,
    expires_unix: u64,
}

pub(crate) fn take_lease(dir: &Path, owner: &str) -> Result<(), &'static str> {
    fs::create_dir_all(dir).map_err(|_| "swarm store unavailable")?;
    let path = dir.join("lease");
    if let Some(current) = read_lease(&path)
        && current.expires_unix > unix_now()
        && current.owner != owner
    {
        return Err("swarm run is active");
    }
    let lease = LeaseFile {
        owner: owner.to_string(),
        expires_unix: unix_now().saturating_add(LEASE_TTL_SECS),
    };
    write_json(&path, &lease)
}

pub(crate) fn release_lease(dir: &Path, owner: &str) {
    let path = dir.join("lease");
    if read_lease(&path).is_some_and(|lease| lease.owner == owner) {
        let _ = fs::remove_file(path);
    }
}

pub(crate) fn run_dir(root: &Path, parent_id: &str, run_id: &str) -> PathBuf {
    root.join(".agents")
        .join(parent_id)
        .join("runs")
        .join(run_id)
}

pub(crate) fn load_run(dir: &Path) -> Option<SwarmRun> {
    let text = fs::read_to_string(dir.join("run.json")).ok()?;
    serde_json::from_str(&text).ok()
}

pub(crate) fn save_run(dir: &Path, run: &SwarmRun) -> Result<(), &'static str> {
    write_json(&dir.join("run.json"), run)
}

pub(crate) fn append_log(dir: &Path, line: &str) -> Result<(), &'static str> {
    fs::create_dir_all(dir).map_err(|_| "swarm store unavailable")?;
    let path = dir.join("log.jsonl");
    let mut current = fs::read_to_string(&path).unwrap_or_default();
    if !current.is_empty() && !current.ends_with('\n') {
        current.push('\n');
    }
    current.push_str(line);
    current.push('\n');
    fs::write(path, current).map_err(|_| "swarm store unavailable")
}

pub(crate) fn read_log(dir: &Path) -> String {
    fs::read_to_string(dir.join("log.jsonl")).unwrap_or_default()
}

pub(crate) fn open_run_id(root: &Path, parent_id: &str) -> Option<String> {
    let path = root
        .join(".agents")
        .join(parent_id)
        .join("runs")
        .join("current");
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

pub(crate) fn set_open_run(root: &Path, parent_id: &str, run_id: &str) -> Result<(), &'static str> {
    let dir = root.join(".agents").join(parent_id).join("runs");
    fs::create_dir_all(&dir).map_err(|_| "swarm store unavailable")?;
    fs::write(dir.join("current"), run_id).map_err(|_| "swarm store unavailable")
}

pub(crate) struct Worktree {
    pub(crate) path: PathBuf,
    pub(crate) branch: String,
}

pub(crate) fn add_worktree(repo: &Path, task_id: &str) -> Result<Worktree, String> {
    require_git_root(repo)?;
    if !safe_task(task_id) {
        return Err("refusing a protected branch".to_string());
    }
    let branch = format!("harn/{task_id}");
    if protected_branch(&branch) {
        return Err("refusing a protected branch".to_string());
    }
    let path = repo.join(".harn").join("worktrees").join(task_id);
    if path.join(".git").exists() {
        return Ok(Worktree { path, branch });
    }
    let head = head_sha(repo)?;
    let status = host_git(repo)
        .args(["worktree", "add", "-b"])
        .arg(&branch)
        .arg(&path)
        .status()
        .map_err(|err| err.to_string())?;
    if !status.success() {
        return Err("git worktree add failed".to_string());
    }
    write_base(repo, task_id, &head)?;
    Ok(Worktree { path, branch })
}

pub(super) fn safe_task(task: &str) -> bool {
    !task.is_empty()
        && task
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn head_sha(repo: &Path) -> Result<String, String> {
    let output = host_git(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err("git could not read HEAD".to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub(super) fn read_base(repo: &Path, task: &str) -> String {
    fs::read_to_string(
        repo.join(".harn")
            .join("worktrees")
            .join(format!("{task}.base")),
    )
    .unwrap_or_default()
    .trim()
    .to_string()
}

fn write_base(repo: &Path, task: &str, sha: &str) -> Result<(), String> {
    let dir = repo.join(".harn").join("worktrees");
    fs::create_dir_all(&dir).map_err(|_| "worktree base cannot be saved".to_string())?;
    fs::write(dir.join(format!("{task}.base")), sha)
        .map_err(|_| "worktree base cannot be saved".to_string())
}

/// Merge `branch` into the current branch. Never pushes. Refuses `main` and `master`.
pub(crate) fn merge_branch(repo: &Path, branch: &str) -> Result<(), String> {
    require_git_root(repo)?;
    if protected_branch(branch) {
        return Err("refusing a merge of a protected branch".to_string());
    }
    let current = host_git(repo)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .map_err(|err| err.to_string())?;
    if !current.status.success() {
        return Err("git could not read the current branch".to_string());
    }
    let name = String::from_utf8_lossy(&current.stdout).trim().to_string();
    if protected_branch(&name) {
        return Err("refusing a merge into a protected branch".to_string());
    }
    let status = host_git(repo)
        .args([
            "-c",
            "commit.gpgsign=false",
            "merge",
            "--no-ff",
            "--no-edit",
            "--",
        ])
        .arg(branch)
        .status()
        .map_err(|err| err.to_string())?;
    if !status.success() {
        return Err("git merge failed".to_string());
    }
    Ok(())
}

/// Host `git` for a repo that a sandboxed agent can change.
///
/// Hooks and `fsmonitor` are off. A hook or a command planted in the repo
/// would otherwise run outside the sandbox.
pub(super) fn host_git(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Harn")
        .env("GIT_AUTHOR_EMAIL", "harn@localhost")
        .env("GIT_COMMITTER_NAME", "Harn")
        .env("GIT_COMMITTER_EMAIL", "harn@localhost")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ]);
    command
}

fn protected_branch(name: &str) -> bool {
    matches!(name, "main" | "master")
}

/// The workspace must be the git root. Git walks up to a parent repo otherwise.
fn require_git_root(repo: &Path) -> Result<(), String> {
    let output = host_git(repo)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err("workspace is not a git root".to_string());
    }
    let reported = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let reported = fs::canonicalize(&reported).unwrap_or(reported);
    let wanted = fs::canonicalize(repo).map_err(|err| err.to_string())?;
    if reported != wanted {
        return Err("workspace is not a git root".to_string());
    }
    Ok(())
}

pub(crate) fn is_git_root(repo: &Path) -> bool {
    require_git_root(repo).is_ok()
}

/// A branch role cannot start outside a git root. The brief runs as generic.
pub(crate) fn role_for_workspace(role: Role, git_root: bool) -> Role {
    if git_root || !role.launch().worktree {
        role
    } else {
        Role::Generic
    }
}

fn failure_text(report: &ChildReport) -> String {
    if report.text.is_empty() {
        "child returned no output".to_string()
    } else {
        report.text.chars().take(4_000).collect()
    }
}

fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|item| item.trim() == line)
}

const MAX_SCOPE_CHARS: usize = 2_048;

fn clip_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn missing_field(key: &str) -> &'static str {
    match key {
        "label" => "label is required",
        "objective" => "objective is required",
        "output_format" => "output format is required",
        "definition_of_done" => "definition of done is required",
        "role" => "role must be generic, explorer, implementer, tester, or reviewer",
        _ => "a swarm brief is required",
    }
}

fn required_text<'a>(value: &'a serde_json::Value, key: &str) -> Result<&'a str, &'static str> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or(missing_field(key))
}

fn string_list(value: &serde_json::Value, key: &str) -> Result<Vec<String>, &'static str> {
    let Some(raw) = value.get(key) else {
        return Ok(Vec::new());
    };
    let items = match raw {
        serde_json::Value::Array(items) => items.clone(),
        serde_json::Value::String(text) => match serde_json::from_str::<serde_json::Value>(text) {
            Ok(serde_json::Value::Array(items)) => items,
            _ => {
                let text = text.trim();
                if text.is_empty() {
                    return Ok(Vec::new());
                }
                return Ok(vec![text.to_string()]);
            }
        },
        _ => return Err("brief list is invalid"),
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let text = item
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or("brief list is invalid")?;
        out.push(text.to_string());
    }
    Ok(out)
}

fn read_lease(path: &Path) -> Option<LeaseFile> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), &'static str> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| "swarm store unavailable")?;
    }
    let text = serde_json::to_string(value).map_err(|_| "swarm store unavailable")?;
    fs::write(path, text).map_err(|_| "swarm store unavailable")
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SwarmLimits;

    fn brief(role: Role, dependency: Dependency, depends_on: &[&str]) -> Brief {
        Brief {
            label: "Task".to_string(),
            role,
            objective: "Do the task.".to_string(),
            scope: vec!["src".to_string()],
            allowed_tools: Vec::new(),
            output_format: "text".to_string(),
            definition_of_done: "the check passes".to_string(),
            dependency,
            depends_on: depends_on.iter().map(|id| (*id).to_string()).collect(),
        }
    }

    fn task(id: &str, role: Role, dependency: Dependency, depends_on: &[&str]) -> SwarmTask {
        new_task(id.to_string(), brief(role, dependency, depends_on))
    }

    #[test]
    fn brief_rejects_a_missing_field_and_an_escaping_scope() {
        let missing = serde_json::json!({
            "label": "Look",
            "role": "explorer"
        });
        assert_eq!(parse_brief(&missing), Err("objective is required"));
        let generic = serde_json::json!({
            "label": "Look",
            "objective": "Read the crate.",
            "scope": ["src/lib.rs"],
            "output_format": "paths",
            "definition_of_done": "the path is cited"
        });
        let brief = parse_brief(&generic).expect("generic default");
        assert_eq!(brief.role, Role::Generic);
        assert!(brief.allowed_tools.is_empty());
        let unknown_role = serde_json::json!({
            "label": "Look",
            "role": "both",
            "objective": "Read the crate.",
            "scope": ["src/lib.rs"],
            "output_format": "paths",
            "definition_of_done": "the path is cited"
        });
        assert_eq!(
            parse_brief(&unknown_role),
            Err("role must be generic, explorer, implementer, tester, or reviewer")
        );
        let escaped = serde_json::json!({
            "label": "Look",
            "role": "explorer",
            "objective": "Read the crate.",
            "scope": ["../etc"],
            "allowed_tools": ["read"],
            "output_format": "paths",
            "definition_of_done": "the path is cited",
            "dependency": "independent",
            "depends_on": []
        });
        let work = std::env::temp_dir().join(format!("harn-scope-{}", std::process::id()));
        std::fs::create_dir_all(&work).expect("workspace");
        let brief = parse_brief(&escaped).expect("shape");
        assert!(!scope_within(&work, &brief.scope[0]));
        let inside = serde_json::json!({
            "label": "Look",
            "role": "explorer",
            "objective": "Read the crate.",
            "scope": ["src/lib.rs"],
            "output_format": "paths",
            "definition_of_done": "the path is cited",
            "dependency": "independent",
            "allowed_tools": ["read"]
        });
        assert!(parse_brief(&inside).is_ok());
        assert!(scope_within(&work, "src/lib.rs"));
        std::fs::create_dir_all(work.join("src")).expect("src");
        std::fs::write(work.join("src/lib.rs"), "fn main() {}\n").expect("file");
        assert!(chunk_scope(&work, "src/lib.rs").is_ok());
        assert!(chunk_scope(&work, "src").is_ok());
        assert!(chunk_scope(&work, ".").is_ok());
        assert_eq!(
            chunk_scope(
                &work,
                "Interpret only the user input and conversation context"
            ),
            Err(CHUNK_SCOPE)
        );
        assert_eq!(chunk_scope(&work, "src/missing.rs"), Err(CHUNK_SCOPE));
        let long = "Read the checkout service. ".repeat(40);
        assert!(scope_within(&work, &long));
        let _ = std::fs::remove_dir_all(work);
        let wide = serde_json::json!({
            "label": "Look",
            "role": "explorer",
            "objective": "Read the crate.",
            "scope": [long],
            "output_format": "paths",
            "definition_of_done": "the path is cited"
        });
        let brief = parse_brief(&wide).expect("long scope");
        assert!(brief.scope[0].chars().count() <= 2_048);
        assert!(!brief.scope[0].is_empty());
    }

    #[test]
    fn omitted_dependency_is_independent_and_an_unknown_value_is_rejected() {
        let omitted = serde_json::json!({
            "label": "Look",
            "role": "explorer",
            "objective": "Read the crate.",
            "scope": ["src/lib.rs"],
            "allowed_tools": ["read"],
            "output_format": "paths",
            "definition_of_done": "the path is cited"
        });
        let brief = parse_brief(&omitted).expect("brief");
        assert_eq!(brief.dependency, Dependency::Independent);
        assert!(brief.depends_on.is_empty());
        let unknown = serde_json::json!({
            "label": "Look",
            "role": "explorer",
            "objective": "Read the crate.",
            "scope": ["src/lib.rs"],
            "allowed_tools": ["read"],
            "output_format": "paths",
            "definition_of_done": "the path is cited",
            "dependency": "both"
        });
        assert_eq!(
            parse_brief(&unknown),
            Err("dependency must be independent or dependent")
        );
    }

    #[test]
    fn independent_tasks_run_together_and_dependent_tasks_wait() {
        let mut run = new_run("run".to_string(), "compare");
        run.tasks
            .push(task("a", Role::Explorer, Dependency::Independent, &[]));
        run.tasks
            .push(task("b", Role::Explorer, Dependency::Independent, &[]));
        run.tasks
            .push(task("c", Role::Explorer, Dependency::Dependent, &["a"]));
        assert_eq!(ready_ids(&run, 3), vec!["a".to_string(), "b".to_string()]);
        run.tasks[0].status = TaskStatus::Verified;
        assert_eq!(ready_ids(&run, 1), vec!["b".to_string()]);
        run.tasks[1].status = TaskStatus::AwaitingVerify;
        assert_eq!(ready_ids(&run, 3), vec!["c".to_string()]);
    }

    #[test]
    fn dag_mermaid_draws_edges_and_skips_a_missing_target() {
        let mut run = new_run("run".to_string(), "compare");
        run.tasks
            .push(task("a", Role::Explorer, Dependency::Independent, &[]));
        run.tasks
            .push(task("b", Role::Tester, Dependency::Independent, &[]));
        run.tasks.push(task(
            "c",
            Role::Implementer,
            Dependency::Dependent,
            &["a", "b", "missing"],
        ));
        let chart = dag_mermaid(&run);
        assert!(chart.starts_with("flowchart TD\n"));
        assert!(chart.contains("n0(\"a · explorer · pending\")"));
        assert!(chart.contains("n1(\"b · tester · pending\")"));
        assert!(chart.contains("n2(\"c · implementer · pending\")"));
        assert!(chart.contains("n0 --> n2"));
        assert!(chart.contains("n1 --> n2"));
        assert!(!chart.contains('['));
        assert!(!chart.contains("missing"));
        assert!(!chart.contains("Do the task."));
        assert!(!chart.contains("src"));
    }

    #[test]
    fn dag_mermaid_empty_run_is_only_the_header() {
        let run = new_run("run".to_string(), "compare");
        assert_eq!(dag_mermaid(&run), "flowchart TD");
    }

    #[test]
    fn dag_mermaid_strips_quotes_and_newlines_from_the_node_label() {
        let mut run = new_run("run".to_string(), "compare");
        let mut task = task(
            "say \"hi\"\n#now",
            Role::Explorer,
            Dependency::Independent,
            &[],
        );
        task.brief.objective = "SECRET_OBJECTIVE".to_string();
        task.brief.scope = vec!["SECRET_SCOPE".to_string()];
        task.result = "SECRET_RESULT".to_string();
        task.failure = "SECRET_ERROR".to_string();
        run.tasks.push(task);
        let chart = dag_mermaid(&run);
        let node = chart.lines().nth(1).expect("node");
        assert_eq!(node.matches('"').count(), 2);
        assert_eq!(node.matches('(').count(), 1);
        assert_eq!(node.matches(')').count(), 1);
        assert!(node.contains("say  hi   now · explorer · pending"));
        assert!(!chart.contains("SECRET_OBJECTIVE"));
        assert!(!chart.contains("SECRET_SCOPE"));
        assert!(!chart.contains("SECRET_RESULT"));
        assert!(!chart.contains("SECRET_ERROR"));
        assert!(!chart.contains('#'));
    }

    #[test]
    fn a_live_lease_blocks_a_second_owner() {
        let dir = std::env::temp_dir().join(format!("harn-lease-{}", unix_now()));
        let _ = fs::remove_dir_all(&dir);
        assert!(take_lease(&dir, "owner-a").is_ok());
        assert_eq!(take_lease(&dir, "owner-b"), Err("swarm run is active"));
        assert!(take_lease(&dir, "owner-a").is_ok());
        let path = dir.join("lease");
        let expired = LeaseFile {
            owner: "owner-a".to_string(),
            expires_unix: 1,
        };
        write_json(&path, &expired).expect("lease");
        assert!(take_lease(&dir, "owner-b").is_ok());
        release_lease(&dir, "owner-b");
        assert!(take_lease(&dir, "owner-c").is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn implementer_is_done_only_after_tester_and_reviewer() {
        let limits = SwarmLimits {
            task_retries: 1,
            ..SwarmLimits::default()
        };
        let mut run = new_run("run".to_string(), "fix");
        run.tasks.push(task(
            "impl",
            Role::Implementer,
            Dependency::Independent,
            &[],
        ));
        run.tasks
            .push(task("test", Role::Tester, Dependency::Dependent, &["impl"]));
        run.tasks.push(task(
            "rev",
            Role::Reviewer,
            Dependency::Dependent,
            &["impl"],
        ));
        let wrote = ChildReport {
            text: "edited the parser".to_string(),
            tools: vec!["write".to_string()],
            shell_ok: false,
            shell_failed: false,
            prompt_tokens: 10,
            steps: 1,
        };
        assert!(matches!(
            apply_report(&mut run, "impl", &wrote, &limits),
            GateEffect::Continue
        ));
        assert_eq!(run.tasks[0].status, TaskStatus::AwaitingVerify);
        let pushed = ChildReport {
            text: "edited the parser".to_string(),
            tools: vec!["shell".to_string()],
            shell_ok: false,
            shell_failed: true,
            prompt_tokens: 4,
            steps: 1,
        };
        apply_report(&mut run, "impl", &pushed, &limits);
        assert_eq!(run.tasks[0].status, TaskStatus::AwaitingVerify);
        let failed = ChildReport {
            text: "tests failed".to_string(),
            tools: vec!["shell".to_string()],
            shell_ok: false,
            shell_failed: true,
            prompt_tokens: 4,
            steps: 1,
        };
        apply_report(&mut run, "test", &failed, &limits);
        assert_eq!(run.tasks[0].status, TaskStatus::Pending);
        assert_eq!(run.tasks[0].retries, 1);
        run.tasks[0].status = TaskStatus::AwaitingVerify;
        let tested = ChildReport {
            text: "tests passed".to_string(),
            tools: vec!["shell".to_string()],
            shell_ok: true,
            shell_failed: false,
            prompt_tokens: 4,
            steps: 1,
        };
        apply_report(&mut run, "test", &tested, &limits);
        assert_eq!(run.tasks[0].status, TaskStatus::AwaitingVerify);
        let rejected = ChildReport {
            text: "verdict: reject".to_string(),
            tools: vec!["read".to_string()],
            shell_ok: false,
            shell_failed: false,
            prompt_tokens: 4,
            steps: 1,
        };
        apply_report(&mut run, "rev", &rejected, &limits);
        assert_eq!(run.tasks[0].status, TaskStatus::Stopped);
        assert_eq!(run.status, RunStatus::Stopped);
        assert!(run.report.contains("verdict: reject"));
    }

    #[test]
    fn a_task_id_resolves_to_the_current_agent() {
        let mut run = new_run("run".to_string(), "look");
        run.tasks
            .push(task("task-1", Role::Explorer, Dependency::Independent, &[]));
        assert_eq!(lookup_agent_id(&run, "task-1"), "task-1");
        run.tasks[0].agent_id = "agent-9".to_string();
        assert_eq!(lookup_agent_id(&run, "task-1"), "agent-9");
        assert_eq!(lookup_agent_id(&run, "agent-9"), "agent-9");
    }

    #[test]
    fn a_full_step_budget_does_not_stop_the_run() {
        let limits = SwarmLimits {
            task_max_steps: 32,
            ..SwarmLimits::default()
        };
        let mut run = new_run("run".to_string(), "look");
        run.tasks
            .push(task("a", Role::Explorer, Dependency::Independent, &[]));
        run.tasks
            .push(task("b", Role::Explorer, Dependency::Independent, &[]));
        let effect = apply_report(
            &mut run,
            "a",
            &ChildReport {
                text: "done: yes".to_string(),
                tools: vec!["read".to_string()],
                shell_ok: false,
                shell_failed: false,
                prompt_tokens: 5,
                steps: 32,
            },
            &limits,
        );
        assert!(matches!(effect, GateEffect::Continue));
        assert_eq!(run.status, RunStatus::Active);
        assert_eq!(run.tasks[0].status, TaskStatus::Verified);
        assert_eq!(run.tasks[1].status, TaskStatus::Pending);
    }

    #[test]
    fn extra_brief_tools_are_dropped_and_an_unusable_list_is_rejected() {
        let mixed = serde_json::json!({
            "label": "Look",
            "role": "explorer",
            "objective": "Read the crate.",
            "scope": ["src/lib.rs"],
            "allowed_tools": ["read", "shell", "plan"],
            "output_format": "paths",
            "definition_of_done": "the path is cited"
        });
        let brief = parse_brief(&mixed).expect("brief");
        assert_eq!(brief.allowed_tools, vec!["read".to_string()]);
        let omitted = serde_json::json!({
            "label": "Look",
            "role": "explorer",
            "objective": "Read the crate.",
            "scope": ["src/lib.rs"],
            "output_format": "paths",
            "definition_of_done": "the path is cited"
        });
        let brief = parse_brief(&omitted).expect("brief");
        assert_eq!(
            brief.allowed_tools,
            vec!["read".to_string(), "ls".to_string(), "grep".to_string()]
        );
        let none = serde_json::json!({
            "label": "Look",
            "role": "reviewer",
            "objective": "Read the diff.",
            "scope": ["src/lib.rs"],
            "allowed_tools": ["shell", "write"],
            "output_format": "text",
            "definition_of_done": "a verdict line"
        });
        assert_eq!(parse_brief(&none), Err("reviewer tools are read, ls, grep"));
        let parent_tool = serde_json::json!({
            "label": "List trees",
            "role": "generic",
            "objective": "List the task worktrees.",
            "scope": ["."],
            "allowed_tools": ["manage_worktrees"],
            "output_format": "text",
            "definition_of_done": "the list is returned"
        });
        assert_eq!(
            parse_brief(&parent_tool),
            Err(
                "generic tools are workspace tools except agents, manage_worktrees, ask_user, dispatch, and schedules"
            )
        );
    }

    #[test]
    fn a_lua_overlay_narrows_the_catalog_and_replaces_the_role_text() {
        let brief = serde_json::json!({
            "label": "Look",
            "role": "explorer",
            "objective": "Read the crate.",
            "scope": ["src/lib.rs"],
            "output_format": "paths",
            "definition_of_done": "the path is cited"
        });
        let mut policy = harn_lua::PolicySpec::default();
        policy.roles.insert(
            "explorer".to_string(),
            harn_lua::RoleOverlay {
                tools: vec![
                    "shell".to_string(),
                    "read".to_string(),
                    "ls".to_string(),
                    "grep".to_string(),
                ],
                instructions: Some("Look only.".to_string()),
            },
        );
        let parsed = match parse_brief_with(&brief, &policy) {
            Ok(brief) => brief,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(
            parsed.allowed_tools,
            vec!["read".to_string(), "ls".to_string(), "grep".to_string()]
        );
        let prompt = child_prompt(&new_task("look".to_string(), parsed.clone()), &policy);
        assert!(prompt.contains("Look only."));
        policy.roles.insert(
            "explorer".to_string(),
            harn_lua::RoleOverlay {
                tools: vec!["read".to_string()],
                instructions: None,
            },
        );
        let parsed = match parse_brief_with(&brief, &policy) {
            Ok(brief) => brief,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(parsed.allowed_tools, vec!["read".to_string()]);
    }

    #[test]
    fn the_lua_tool_ceiling_matches_the_catalog() {
        let probes = [
            "read",
            "ls",
            "grep",
            "write",
            "apply_patch",
            "delete",
            "shell",
            "agents",
            "manage_worktrees",
            "ask_user",
            "dispatch",
            "schedules",
            "fetch",
        ];
        for role in ["generic", "explorer", "implementer", "tester", "reviewer"] {
            let spec = crate::plugins::coding::spec_for_disk_role(role)
                .unwrap_or_else(|| panic!("missing {role}"));
            for tool in probes {
                assert_eq!(
                    spec.tools.single_attended.allows(tool),
                    harn_lua::ceiling_allows(role, tool),
                    "{role} {tool}"
                );
            }
        }
    }

    #[test]
    fn a_stacked_implementer_is_verified_by_the_judges_of_its_dependent() {
        let limits = SwarmLimits::default();
        let mut run = new_run("run".to_string(), "pair");
        run.tasks.push(task(
            "parse",
            Role::Implementer,
            Dependency::Independent,
            &[],
        ));
        run.tasks.push(task(
            "format",
            Role::Implementer,
            Dependency::Dependent,
            &["parse"],
        ));
        run.tasks.push(task(
            "test",
            Role::Tester,
            Dependency::Dependent,
            &["format"],
        ));
        run.tasks.push(task(
            "rev",
            Role::Reviewer,
            Dependency::Dependent,
            &["format"],
        ));
        for task in &mut run.tasks {
            task.branch = "harn/parse".to_string();
        }
        run.tasks[0].status = TaskStatus::AwaitingVerify;
        run.tasks[1].status = TaskStatus::AwaitingVerify;
        let tested = ChildReport {
            text: "tests passed".to_string(),
            tools: vec!["shell".to_string()],
            shell_ok: true,
            shell_failed: false,
            prompt_tokens: 4,
            steps: 1,
        };
        let accepted = ChildReport {
            text: "verdict: accept".to_string(),
            tools: vec!["read".to_string()],
            shell_ok: false,
            shell_failed: false,
            prompt_tokens: 4,
            steps: 1,
        };
        let mut split = run.clone();
        split.tasks[1].branch = "harn/format".to_string();
        apply_report(&mut run, "test", &tested, &limits);
        apply_report(&mut run, "rev", &accepted, &limits);
        assert_eq!(run.tasks[0].status, TaskStatus::Verified);
        assert_eq!(run.status, RunStatus::Done);
        apply_report(&mut split, "test", &tested, &limits);
        apply_report(&mut split, "rev", &accepted, &limits);
        assert_eq!(split.tasks[1].status, TaskStatus::Verified);
        assert_eq!(split.tasks[0].status, TaskStatus::AwaitingVerify);
    }

    #[test]
    fn brief_accepts_list_fields_as_json_strings() {
        let brief = parse_brief(&serde_json::json!({
            "label": "Project Scout",
            "role": "explorer",
            "objective": "Identify the project.",
            "output_format": "Markdown report",
            "definition_of_done": "The report names the project.",
            "dependency": "independent",
            "depends_on": "[]",
            "scope": "[\"README\", \"Cargo.toml\"]"
        }))
        .expect("string lists");
        assert_eq!(
            brief.scope,
            vec!["README".to_string(), "Cargo.toml".to_string()]
        );
        assert!(brief.depends_on.is_empty());
        let one = parse_brief(&serde_json::json!({
            "label": "Look",
            "role": "explorer",
            "objective": "Read the crate.",
            "scope": "src/lib.rs",
            "output_format": "paths",
            "definition_of_done": "the path is cited"
        }))
        .expect("plain scope");
        assert_eq!(one.scope, vec!["src/lib.rs".to_string()]);
        let aliased = parse_brief(&serde_json::json!({
            "label": "Project survey",
            "profile": "explorer",
            "prompt": "Identify the project and cite the files you read.",
            "output_format": "Markdown report",
            "definition_of_done": "The report names the project.",
            "dependency": "independent",
            "depends_on": "[]",
            "scope": "[\"workspace root\"]"
        }))
        .expect("prompt and profile");
        assert_eq!(aliased.role, Role::Explorer);
        assert_eq!(
            aliased.objective,
            "Identify the project and cite the files you read."
        );
        assert_eq!(aliased.scope, vec!["workspace root".to_string()]);
    }

    #[test]
    fn reviewer_accept_verifies_the_implementer() {
        let limits = SwarmLimits::default();
        let mut run = new_run("run".to_string(), "fix");
        run.tasks.push(task(
            "impl",
            Role::Implementer,
            Dependency::Independent,
            &[],
        ));
        run.tasks[0].status = TaskStatus::AwaitingVerify;
        run.tasks
            .push(task("test", Role::Tester, Dependency::Dependent, &["impl"]));
        run.tasks.push(task(
            "rev",
            Role::Reviewer,
            Dependency::Dependent,
            &["impl"],
        ));
        apply_report(
            &mut run,
            "test",
            &ChildReport {
                text: "ok".to_string(),
                tools: vec!["shell".to_string()],
                shell_ok: true,
                shell_failed: false,
                prompt_tokens: 1,
                steps: 1,
            },
            &limits,
        );
        apply_report(
            &mut run,
            "rev",
            &ChildReport {
                text: "looks right\nverdict: accept".to_string(),
                tools: vec!["read".to_string()],
                shell_ok: false,
                shell_failed: false,
                prompt_tokens: 1,
                steps: 1,
            },
            &limits,
        );
        assert_eq!(run.tasks[0].status, TaskStatus::Verified);
        assert_eq!(run.status, RunStatus::Done);
    }

    #[test]
    fn worktree_merge_stays_off_the_protected_branches() {
        let root = std::env::temp_dir().join(format!("harn-wt-{}", unix_now()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("dir");
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .status()
                .expect("git");
            assert!(status.success(), "{args:?}");
        };
        git(&["init", "-b", "dev"]);
        git(&[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ]);
        for hook in ["post-checkout", "post-merge"] {
            let path = root.join(".git/hooks").join(hook);
            fs::write(
                &path,
                format!("#!/bin/sh\ntouch \"{}/ran-{hook}\"\n", root.display()),
            )
            .expect("hook");
            let mut mode = fs::metadata(&path).expect("hook meta").permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o755);
            fs::set_permissions(&path, mode).expect("hook mode");
        }
        let tree = add_worktree(&root, "task1").expect("worktree");
        fs::write(tree.path.join("note.txt"), "hello").expect("write");
        let commit = Command::new("git")
            .arg("-C")
            .arg(&tree.path)
            .args([
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "add",
                "note.txt",
            ])
            .status()
            .expect("add");
        assert!(commit.success());
        let commit = Command::new("git")
            .arg("-C")
            .arg(&tree.path)
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-m",
                "note",
            ])
            .status()
            .expect("commit");
        assert!(commit.success());
        merge_branch(&root, &tree.branch).expect("merge");
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).expect("note"),
            "hello"
        );
        assert!(!root.join("ran-post-checkout").exists());
        assert!(!root.join("ran-post-merge").exists());
        let switched = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["checkout", "-b", "main"])
            .status()
            .expect("branch");
        assert!(switched.success());
        let refused = merge_branch(&root, &tree.branch);
        assert!(refused.is_err(), "{refused:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn worktree_add_refuses_a_directory_inside_another_repo() {
        let root = std::env::temp_dir().join(format!("harn-wt-inner-{}", unix_now()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("dir");
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .status()
                .expect("git");
            assert!(status.success(), "{args:?}");
        };
        git(&["init", "-b", "dev"]);
        let inner = root.join("scratch");
        fs::create_dir_all(&inner).expect("inner");
        let added = add_worktree(&inner, "task1");
        assert!(matches!(added, Err(ref message) if message.contains("not a git root")));
        assert!(!inner.join(".harn").exists());
        let listed = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .expect("list");
        let text = String::from_utf8_lossy(&listed.stdout);
        assert!(!text.contains("task1"), "{text}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failed_start_fails_the_waiting_dependent() {
        let mut run = new_run("run".to_string(), "copy");
        run.tasks.push(task(
            "writer",
            Role::Implementer,
            Dependency::Independent,
            &[],
        ));
        run.tasks.push(task(
            "copier",
            Role::Generic,
            Dependency::Dependent,
            &["writer"],
        ));
        fail_unstarted(
            &mut run,
            &["writer".to_string()],
            "workspace is not a git root",
        );
        assert_eq!(run.tasks[0].status, TaskStatus::Failed);
        assert_eq!(run.tasks[1].status, TaskStatus::Failed);
        assert_eq!(run.tasks[1].failure, "workspace is not a git root");
    }

    #[test]
    fn a_branch_role_becomes_generic_outside_a_git_root() {
        assert_eq!(role_for_workspace(Role::Implementer, false), Role::Generic);
        assert_eq!(
            role_for_workspace(Role::Implementer, true),
            Role::Implementer
        );
        assert_eq!(role_for_workspace(Role::Explorer, false), Role::Explorer);
    }

    #[test]
    fn a_label_dependency_starts_after_that_task_is_verified() {
        let mut run = new_run("run".to_string(), "copy");
        let mut writer = task("writer-id", Role::Generic, Dependency::Independent, &[]);
        writer.brief.label = "Write draft".to_string();
        writer.status = TaskStatus::Verified;
        let mut copier = task(
            "copier-id",
            Role::Generic,
            Dependency::Dependent,
            &["Write draft"],
        );
        copier.brief.label = "Copy".to_string();
        run.tasks.push(writer);
        run.tasks.push(copier);
        assert_eq!(ready_ids(&run, 4), vec!["copier-id".to_string()]);
    }

    #[test]
    fn a_spawn_id_dependency_starts_and_verifies_the_judges() {
        let limits = SwarmLimits {
            task_retries: 1,
            ..SwarmLimits::default()
        };
        let mut run = new_run("run".to_string(), "fix");
        let mut writer = task("impl", Role::Implementer, Dependency::Independent, &[]);
        writer.status = TaskStatus::AwaitingVerify;
        writer.agent_id = "agent-1".to_string();
        run.tasks.push(writer);
        run.tasks.push(task(
            "test",
            Role::Tester,
            Dependency::Dependent,
            &["agent-1"],
        ));
        run.tasks.push(task(
            "rev",
            Role::Reviewer,
            Dependency::Dependent,
            &["agent-1"],
        ));
        assert_eq!(
            ready_ids(&run, 4),
            vec!["test".to_string(), "rev".to_string()]
        );
        let failed = ChildReport {
            text: "tests failed".to_string(),
            tools: vec!["shell".to_string()],
            shell_ok: false,
            shell_failed: true,
            prompt_tokens: 4,
            steps: 1,
        };
        apply_report(&mut run, "test", &failed, &limits);
        assert_eq!(run.tasks[0].status, TaskStatus::Pending);
        assert!(run.tasks[0].agent_id.is_empty());
        assert_eq!(run.tasks[1].status, TaskStatus::Pending);
        run.tasks[0].status = TaskStatus::AwaitingVerify;
        run.tasks[0].agent_id = "agent-1".to_string();
        let tested = ChildReport {
            text: "tests passed".to_string(),
            tools: vec!["shell".to_string()],
            shell_ok: true,
            shell_failed: false,
            prompt_tokens: 4,
            steps: 1,
        };
        apply_report(&mut run, "test", &tested, &limits);
        let accepted = ChildReport {
            text: "verdict: accept".to_string(),
            tools: vec!["read".to_string()],
            shell_ok: false,
            shell_failed: false,
            prompt_tokens: 4,
            steps: 1,
        };
        apply_report(&mut run, "rev", &accepted, &limits);
        assert_eq!(run.tasks[0].status, TaskStatus::Verified);
    }

    #[test]
    fn a_review_scope_uses_the_existing_worktree() {
        let root = std::env::temp_dir().join(format!(
            "harn-review-place-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("root");
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Harn Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Harn Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .expect("git");
            assert!(status.success());
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "--allow-empty", "-m", "base"]);
        let tree = root.join(".mancer").join("worktrees").join("review1");
        let status = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["worktree", "add", "-b", "mancer/review1"])
            .arg(&tree)
            .arg("HEAD")
            .status()
            .expect("worktree");
        assert!(status.success());
        let scope = vec![".mancer/worktrees/review1/note.txt".to_string()];
        let placed = child_place(&root, Role::Implementer, &scope, "", "");
        assert_eq!(placed.branch, "mancer/review1");
        assert!(!placed.needs_worktree);
        assert_eq!(
            PathBuf::from(&placed.worktree)
                .canonicalize()
                .expect("tree"),
            tree.canonicalize().expect("review")
        );
        let plain = child_place(
            &root,
            Role::Implementer,
            &["src/lib.rs".to_string()],
            "",
            "",
        );
        assert!(plain.needs_worktree);
        assert!(plain.worktree.is_empty());
        let _ = fs::remove_dir_all(&root);
    }
}
