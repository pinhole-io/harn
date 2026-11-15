//! One agent the host can run.
//!
//! The spec owns the prompt, the tool policy, the limits, and the child ids.
//! The host does not match on a coding role.

/// How many model rounds one agent may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoundBudget {
    /// Use the server `max_tool_rounds` value.
    Server,
    /// Use this count.
    Fixed(u32),
    /// Use the swarm task step cap.
    SwarmSteps,
}

/// Where the coordination mode comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoordinationSource {
    /// Use the server coordination mode.
    Server,
    /// Always single. The agent cannot orchestrate.
    Single,
}

/// How a swarm child result counts as done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DoneCheck {
    /// This agent is not a swarm child.
    None,
    /// The reply text is not empty.
    NonEmpty,
    /// A read tool ran and the reply contains `done: yes`.
    EvidenceLine,
    /// Shell ran and no shell call failed.
    ShellOk,
    /// The reply contains `verdict: accept`.
    VerdictAccept,
}

/// Names one turn may call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolSet {
    /// Every registered tool.
    All,
    /// Only these names.
    Only(&'static [&'static str]),
    /// Every tool except these names.
    Except(&'static [&'static str]),
}

impl ToolSet {
    pub(crate) fn only_names(self) -> &'static [&'static str] {
        match self {
            Self::Only(names) => names,
            Self::All | Self::Except(_) => &[],
        }
    }

    pub(crate) fn allows(self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(names) => names.contains(&name),
            Self::Except(names) => !names.contains(&name),
        }
    }
}

/// Tool sets for single and orchestrate, attended and unattended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ToolPolicy {
    pub(crate) single_attended: ToolSet,
    pub(crate) single_unattended: ToolSet,
    pub(crate) orchestrate_attended: ToolSet,
    pub(crate) orchestrate_unattended: ToolSet,
}

impl ToolPolicy {
    pub(crate) const fn same(set: ToolSet) -> Self {
        Self {
            single_attended: set,
            single_unattended: set,
            orchestrate_attended: set,
            orchestrate_unattended: set,
        }
    }

    /// Pick the set for this coordination mode and turn.
    pub(crate) fn select(self, single: bool, unattended: bool) -> ToolSet {
        match (single, unattended) {
            (true, false) => self.single_attended,
            (true, true) => self.single_unattended,
            (false, false) => self.orchestrate_attended,
            (false, true) => self.orchestrate_unattended,
        }
    }
}

/// Fields that differ for each coding child. Shared flags live in [`AgentSpec::child`].
pub(crate) struct ChildAgent {
    pub(crate) id: &'static str,
    /// Role paragraph. The swarm task starts with this text.
    pub(crate) role: &'static str,
    /// System text. The catalog builds this from `role`.
    pub(crate) prompt: &'static str,
    pub(crate) tools: ToolPolicy,
    pub(crate) max_tool_rounds: RoundBudget,
    /// Driver ids the chooser may pick.
    pub(crate) drivers: &'static [&'static str],
    pub(crate) worktree: bool,
    pub(crate) done_check: DoneCheck,
    /// An implementer waits for its judges. Other roles verify themselves.
    pub(crate) awaits_verify: bool,
    /// Error when a brief names tools this agent cannot use.
    pub(crate) tools_error: &'static str,
}

/// Definition the runtime loads for one agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AgentSpec {
    pub(crate) id: &'static str,
    /// System text. Empty adds no identity block.
    pub(crate) prompt: &'static str,
    /// Text the swarm puts at the start of the child task.
    pub(crate) instructions: &'static str,
    pub(crate) tools: ToolPolicy,
    pub(crate) max_tool_rounds: RoundBudget,
    pub(crate) coordination: CoordinationSource,
    /// Driver ids the chooser may pick. One id skips the chooser.
    pub(crate) drivers: &'static [&'static str],
    pub(crate) worktree: bool,
    pub(crate) done_check: DoneCheck,
    /// Agent ids this agent may start.
    pub(crate) children: &'static [&'static str],
    /// The server may run the swarm path when coordination is orchestrate.
    pub(crate) swarm: bool,
    /// This is a user-facing conversation, not a child runtime.
    pub(crate) primary: bool,
    /// An implementer waits for its judges. Other roles verify themselves.
    pub(crate) awaits_verify: bool,
    /// Error when a brief names tools this agent cannot use.
    pub(crate) tools_error: &'static str,
}

impl AgentSpec {
    /// A child agent. Coordination is single, it has no children, and it is not primary.
    pub(crate) const fn child(child: ChildAgent) -> Self {
        Self {
            id: child.id,
            prompt: child.prompt,
            instructions: child.role,
            tools: child.tools,
            max_tool_rounds: child.max_tool_rounds,
            coordination: CoordinationSource::Single,
            drivers: child.drivers,
            worktree: child.worktree,
            done_check: child.done_check,
            children: &[],
            swarm: false,
            primary: false,
            awaits_verify: child.awaits_verify,
            tools_error: child.tools_error,
        }
    }

    pub(crate) fn allows_child(self, id: &str) -> bool {
        self.children.contains(&id)
    }

    pub(crate) fn rounds(self, server: u32, swarm_steps: u32) -> u32 {
        match self.max_tool_rounds {
            RoundBudget::Server => server,
            RoundBudget::Fixed(count) => count,
            RoundBudget::SwarmSteps => swarm_steps,
        }
    }

    pub(crate) fn coordination_mode(
        self,
        server: crate::config::CoordinationMode,
    ) -> crate::config::CoordinationMode {
        match self.coordination {
            CoordinationSource::Server => server,
            CoordinationSource::Single => crate::config::CoordinationMode::Single,
        }
    }

    pub(crate) fn single(self, server: crate::config::CoordinationMode) -> bool {
        self.coordination_mode(server) == crate::config::CoordinationMode::Single
    }
}
