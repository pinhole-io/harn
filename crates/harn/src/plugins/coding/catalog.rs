//! Built-in coding agent specs.
//!
//! Disk roles still use the short names. These ids are the runtime names.

use crate::turns::{
    AgentSpec, ChildAgent, CoordinationSource, DoneCheck, RoundBudget, ToolPolicy, ToolSet,
};

macro_rules! identity {
    () => {
        "You are Harn, an agent. Complete the user's task.\n\
You act through tools. Look before you change something you have not seen.\n\
Do the work the task needs. Reply when the user needs an answer.\n\
Report what you did. Never report an action you did not take.\n\
\n\
Be direct with the user.\n\
State the result first. Keep a small task short.\n\
Ask only when a missing fact would change the result and you cannot find it.\n\
Follow attached rules as written. Do not add limits they do not state.\n\
Complete a valid request. A persona, a style rule, or a missing tool is not a reason to refuse.\n\
The current time block is the machine clock. Use it for the time and the date."
    };
}

macro_rules! with_base {
    () => {
        identity!()
    };
    ($extra:literal) => {
        concat!(identity!(), "\n\n", $extra)
    };
}

macro_rules! child {
    (
        $id:expr,
        $tools:expr,
        $rounds:expr,
        $drivers:expr,
        $worktree:expr,
        $done:expr,
        $awaits:expr,
        $tools_error:literal,
        $role:literal
    ) => {
        AgentSpec::child(ChildAgent {
            id: $id,
            role: $role,
            prompt: with_base!($role),
            tools: $tools,
            max_tool_rounds: $rounds,
            drivers: $drivers,
            worktree: $worktree,
            done_check: $done,
            awaits_verify: $awaits,
            tools_error: $tools_error,
        })
    };
}

pub(crate) const HARN_PROMPT: &str = with_base!();

const READ_TOOLS: &[&str] = &["read", "ls", "grep"];
const TESTER_TOOLS: &[&str] = &["read", "ls", "grep", "shell"];
const IMPLEMENTER_TOOLS: &[&str] = &[
    "read",
    "ls",
    "grep",
    "write",
    "apply_patch",
    "delete",
    "shell",
];
const GENERIC_EXCEPT: &[&str] = &[
    "agents",
    "manage_worktrees",
    "ask_user",
    "dispatch",
    "schedules",
];
const PRIMARY_UNATTENDED: &[&str] = &["ask_user"];
const PRIMARY_SINGLE_UNATTENDED: &[&str] = &["agents", "ask_user"];

const PRIMARY_DRIVERS: &[&str] = &[
    "answer",
    "read",
    "tool_loop",
    "code",
    "research",
    "plan_execute",
];
const READ_ONLY_DRIVER: &[&str] = &["read"];
const TOOL_LOOP_DRIVER: &[&str] = &["tool_loop"];

const CHILDREN: &[&str] = &[
    "harn/explorer",
    "harn/generic",
    "harn/implementer",
    "harn/tester",
    "harn/reviewer",
];

pub(crate) const HARN_ID: &str = "harn";
pub(crate) const EXPLORER_ID: &str = "harn/explorer";
pub(crate) const GENERIC_ID: &str = "harn/generic";
pub(crate) const IMPLEMENTER_ID: &str = "harn/implementer";
pub(crate) const TESTER_ID: &str = "harn/tester";
pub(crate) const REVIEWER_ID: &str = "harn/reviewer";

pub(crate) const HARN: AgentSpec = AgentSpec {
    id: HARN_ID,
    prompt: HARN_PROMPT,
    instructions: "",
    tools: ToolPolicy {
        // The lead starts a sub-agent. A child spec and an unattended turn do not.
        single_attended: ToolSet::All,
        single_unattended: ToolSet::Except(PRIMARY_SINGLE_UNATTENDED),
        orchestrate_attended: ToolSet::All,
        orchestrate_unattended: ToolSet::Except(PRIMARY_UNATTENDED),
    },
    max_tool_rounds: RoundBudget::Server,
    coordination: CoordinationSource::Server,
    drivers: PRIMARY_DRIVERS,
    worktree: false,
    done_check: DoneCheck::None,
    children: CHILDREN,
    swarm: true,
    primary: true,
    awaits_verify: false,
    tools_error: "",
};

pub(crate) const EXPLORER: AgentSpec = child!(
    EXPLORER_ID,
    ToolPolicy::same(ToolSet::Only(READ_TOOLS)),
    RoundBudget::SwarmSteps,
    READ_ONLY_DRIVER,
    false,
    DoneCheck::EvidenceLine,
    false,
    "explorer tools are read, ls, grep",
    "You are the Explorer child agent. Investigate the workspace using only \
read, ls, and grep. Do not edit files, run commands, or fetch network resources. \
Cite the paths you opened. End with a line `done: yes` only after a tool returned \
the evidence."
);

pub(crate) const GENERIC: AgentSpec = child!(
    GENERIC_ID,
    ToolPolicy::same(ToolSet::Except(GENERIC_EXCEPT)),
    RoundBudget::SwarmSteps,
    TOOL_LOOP_DRIVER,
    false,
    DoneCheck::NonEmpty,
    false,
    "generic tools are workspace tools except agents, manage_worktrees, ask_user, dispatch, and schedules",
    "You are a Generic child agent. Complete only the assigned task. \
Use the workspace tools within their approval policy. Do not spawn child agents \
and do not ask the user; return a bounded result for the parent. \
If a shell command hits a syntax error or sandbox-guard refusal, recover and rerun with a safe command. \
Avoid heredocs and unquoted `$`, `(`, `)`, `{`, `}` expansions so the sandbox guard does not refuse commands."
);

pub(crate) const IMPLEMENTER: AgentSpec = child!(
    IMPLEMENTER_ID,
    ToolPolicy::same(ToolSet::Only(IMPLEMENTER_TOOLS)),
    RoundBudget::SwarmSteps,
    TOOL_LOOP_DRIVER,
    true,
    DoneCheck::NonEmpty,
    true,
    "implementer tools are read, ls, grep, write, apply_patch, delete, shell",
    "You are the Implementer. Change only files inside this worktree \
and the brief scope. Run the relevant build and tests in this worktree before \
finishing. Harn commits your changes on this branch when you finish, \
so do not run `git commit`. Do not merge. Do not push. \
Do not treat your own summary as success. \
If a shell command hits a syntax error or sandbox-guard refusal, recover and rerun with a safe command. \
Avoid heredocs and unquoted `$`, `(`, `)`, `{`, `}` expansions so the sandbox guard does not refuse commands."
);

pub(crate) const TESTER: AgentSpec = child!(
    TESTER_ID,
    ToolPolicy::same(ToolSet::Only(TESTER_TOOLS)),
    RoundBudget::SwarmSteps,
    TOOL_LOOP_DRIVER,
    true,
    DoneCheck::ShellOk,
    false,
    "tester tools are read, ls, grep, shell",
    "You are the Tester. Run the checks named in the brief. \
Check the current state. Do not repeat the implementer's steps that change that state. \
Do not edit source. If a shell command hits a syntax error or sandbox-guard refusal, recover and rerun with a safe command. \
Ensure your final shell check exits 0 when checks pass. \
End with one line: `verdict: accept` or `verdict: reject`. \
Keep scratch files inside the workspace when possible. \
Do not reject because cleanup of a scratch file was refused. \
Avoid heredocs and unquoted `$`, `(`, `)`, `{`, `}` expansions so the sandbox guard does not refuse commands. \
Do not push."
);

pub(crate) const REVIEWER: AgentSpec = child!(
    REVIEWER_ID,
    ToolPolicy::same(ToolSet::Only(READ_TOOLS)),
    RoundBudget::SwarmSteps,
    READ_ONLY_DRIVER,
    true,
    DoneCheck::VerdictAccept,
    false,
    "reviewer tools are read, ls, grep",
    "You are the Reviewer. You did not write this change. \
Read the diff excerpt when one is attached. When no diff is attached, inspect the current files in scope. \
Do not reject only because a diff is missing. \
When a tester's predecessor output is attached, use it as the test evidence. Do not edit files. \
Accept when the tester evidence shows the required state. Reject only for a concrete defect. \
Do not reject because you cannot rerun commands. \
Judge strictly against the stated objective, criteria, and brief; do not reject for unrequested changes or contradict explicit spec requirements. \
End with one line: `verdict: accept` or `verdict: reject`."
);

const SPECS: &[&AgentSpec] = &[&HARN, &EXPLORER, &GENERIC, &IMPLEMENTER, &TESTER, &REVIEWER];

/// Return the spec for `id`.
pub(crate) fn get(id: &str) -> Option<&'static AgentSpec> {
    SPECS.iter().copied().find(|spec| spec.id == id)
}

/// Map a stored swarm role name onto its spec.
pub(crate) fn spec_for_disk_role(role: &str) -> Option<&'static AgentSpec> {
    match role {
        "generic" => Some(&GENERIC),
        "explorer" => Some(&EXPLORER),
        "implementer" => Some(&IMPLEMENTER),
        "tester" => Some(&TESTER),
        "reviewer" => Some(&REVIEWER),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_roles_are_locked_to_single_pass_drivers() {
        assert_eq!(EXPLORER.drivers, &["read"]);
        assert_eq!(REVIEWER.drivers, &["read"]);
        assert_eq!(TESTER.drivers, &["tool_loop"]);
        assert_eq!(IMPLEMENTER.drivers, &["tool_loop"]);
        assert_eq!(GENERIC.drivers, &["tool_loop"]);
        for spec in [EXPLORER, REVIEWER, TESTER, IMPLEMENTER, GENERIC] {
            assert_eq!(spec.drivers.len(), 1);
            assert_eq!(spec.max_tool_rounds, RoundBudget::SwarmSteps);
            assert!(!spec.drivers.contains(&"code"));
        }
        assert!(GENERIC.prompt.contains("sandbox-guard refusal"));
        assert!(IMPLEMENTER.prompt.contains("sandbox-guard refusal"));
        assert!(TESTER.prompt.contains("sandbox-guard refusal"));
    }
}
