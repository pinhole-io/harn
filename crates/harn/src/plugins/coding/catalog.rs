//! Built-in coding agent specs.
//!
//! Disk roles still use the short names. These ids are the runtime names.

use crate::turns::{AgentSpec, CoordinationSource, DoneCheck, RoundBudget, ToolPolicy, ToolSet};

macro_rules! with_base {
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
    ($extra:literal) => {
        concat!(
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
The current time block is the machine clock. Use it for the time and the date.\n\
\n",
            $extra
        )
    };
}

pub(crate) const HARN_PROMPT: &str = with_base!();

const EXPLORER_INSTRUCTIONS: &str = "\
You are the Explorer. Investigate with read, ls, and grep only. \
Do not edit files or run commands. Cite the paths you opened. \
End with a line `done: yes` only after a tool returned the evidence.";

const EXPLORER_PROMPT: &str = with_base!(
    "You are the Explorer child agent. Investigate the workspace using only \
read, ls, and grep. Do not edit files, run commands, or fetch network resources. \
Return concise findings and cite relevant paths."
);

const GENERIC_INSTRUCTIONS: &str = "\
You are a Generic child agent. Complete only the assigned task. \
Use the workspace tools within their approval policy. Do not spawn child agents \
and do not ask the user; return a bounded result for the parent.";

const GENERIC_PROMPT: &str = with_base!(
    "You are a Generic child agent. Complete only the assigned task. \
Use the workspace tools within their approval policy. Do not spawn child agents \
and do not ask the user; return a bounded result for the parent."
);

const IMPLEMENTER_INSTRUCTIONS: &str = "\
You are the Implementer. Change only files inside this worktree \
and the brief scope. Harn commits your changes on this branch when you finish, \
so do not run `git commit`. Do not merge. Do not push. \
Do not treat your own summary as success.";

const IMPLEMENTER_PROMPT: &str = with_base!(
    "You are the Implementer. Change only files inside this worktree \
and the brief scope. Harn commits your changes on this branch when you finish, \
so do not run `git commit`. Do not merge. Do not push. \
Do not treat your own summary as success."
);

const TESTER_INSTRUCTIONS: &str = "\
You are the Tester. Run the checks named in the brief. \
Do not edit source. A failing command is a failed task. \
Do not push.";

const TESTER_PROMPT: &str = with_base!(
    "You are the Tester. Run the checks named in the brief. \
Do not edit source. A failing command is a failed task. \
Do not push."
);

const REVIEWER_INSTRUCTIONS: &str = "\
You are the Reviewer. You did not write this change. \
Read the diff and the test output. Do not edit files. \
End with one line: `verdict: accept` or `verdict: reject`.";

const REVIEWER_PROMPT: &str = with_base!(
    "You are the Reviewer. You did not write this change. \
Read the diff and the test output. Do not edit files. \
End with one line: `verdict: accept` or `verdict: reject`."
);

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
const GENERIC_EXCEPT: &[&str] = &["agents", "ask_user", "dispatch", "schedules"];
const PRIMARY_SINGLE: &[&str] = &["agents"];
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
const CHILD_DRIVERS: &[&str] = &["answer", "read", "tool_loop", "code", "research"];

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
        single_attended: ToolSet::Except(PRIMARY_SINGLE),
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

pub(crate) const EXPLORER: AgentSpec = AgentSpec {
    id: EXPLORER_ID,
    prompt: EXPLORER_PROMPT,
    instructions: EXPLORER_INSTRUCTIONS,
    tools: ToolPolicy::same(ToolSet::Only(READ_TOOLS)),
    max_tool_rounds: RoundBudget::Fixed(256),
    coordination: CoordinationSource::Single,
    drivers: CHILD_DRIVERS,
    worktree: false,
    done_check: DoneCheck::EvidenceLine,
    children: &[],
    swarm: false,
    primary: false,
    awaits_verify: false,
    tools_error: "explorer tools are read, ls, grep",
};

pub(crate) const GENERIC: AgentSpec = AgentSpec {
    id: GENERIC_ID,
    prompt: GENERIC_PROMPT,
    instructions: GENERIC_INSTRUCTIONS,
    tools: ToolPolicy::same(ToolSet::Except(GENERIC_EXCEPT)),
    max_tool_rounds: RoundBudget::Fixed(256),
    coordination: CoordinationSource::Single,
    drivers: PRIMARY_DRIVERS,
    worktree: false,
    done_check: DoneCheck::NonEmpty,
    children: &[],
    swarm: false,
    primary: false,
    awaits_verify: false,
    tools_error: "generic tools are workspace tools except agents, ask_user, dispatch, and schedules",
};

pub(crate) const IMPLEMENTER: AgentSpec = AgentSpec {
    id: IMPLEMENTER_ID,
    prompt: IMPLEMENTER_PROMPT,
    instructions: IMPLEMENTER_INSTRUCTIONS,
    tools: ToolPolicy::same(ToolSet::Only(IMPLEMENTER_TOOLS)),
    max_tool_rounds: RoundBudget::SwarmSteps,
    coordination: CoordinationSource::Single,
    drivers: CHILD_DRIVERS,
    worktree: true,
    done_check: DoneCheck::NonEmpty,
    children: &[],
    swarm: false,
    primary: false,
    awaits_verify: true,
    tools_error: "implementer tools are read, ls, grep, write, apply_patch, delete, shell",
};

pub(crate) const TESTER: AgentSpec = AgentSpec {
    id: TESTER_ID,
    prompt: TESTER_PROMPT,
    instructions: TESTER_INSTRUCTIONS,
    tools: ToolPolicy::same(ToolSet::Only(TESTER_TOOLS)),
    max_tool_rounds: RoundBudget::SwarmSteps,
    coordination: CoordinationSource::Single,
    drivers: CHILD_DRIVERS,
    worktree: true,
    done_check: DoneCheck::ShellOk,
    children: &[],
    swarm: false,
    primary: false,
    awaits_verify: false,
    tools_error: "tester tools are read, ls, grep, shell",
};

pub(crate) const REVIEWER: AgentSpec = AgentSpec {
    id: REVIEWER_ID,
    prompt: REVIEWER_PROMPT,
    instructions: REVIEWER_INSTRUCTIONS,
    tools: ToolPolicy::same(ToolSet::Only(READ_TOOLS)),
    max_tool_rounds: RoundBudget::SwarmSteps,
    coordination: CoordinationSource::Single,
    drivers: CHILD_DRIVERS,
    worktree: true,
    done_check: DoneCheck::VerdictAccept,
    children: &[],
    swarm: false,
    primary: false,
    awaits_verify: false,
    tools_error: "reviewer tools are read, ls, grep",
};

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
