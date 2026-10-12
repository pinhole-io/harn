//! Sidecar control state for one conversation run.

/// Lane selected after triage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lane {
    Answer,
    /// Workspace inspection. The machine keeps read-only tools.
    Read,
    ToolLoop,
    /// Code changes. The model must run tests before it reports done.
    Code,
    PlanExecute,
}

/// Risk level for one plan step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Risk {
    Read,
    Write,
    Destructive,
}

impl Risk {
    pub(crate) fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "read" => Self::Read,
            "destructive" => Self::Destructive,
            _ => Self::Write,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Destructive => "destructive",
        }
    }
}

/// Task family used when picking a verifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Variants are selected by plugin workflows.
pub(crate) enum TaskType {
    Chat,
    Lookup,
    Code,
    Config,
    Research,
    Data,
}

/// Status of one plan step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepStatus {
    Pending,
    Running,
    Done,
    Failed,
}

/// One step in a plan-execute run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) id: String,
    pub(crate) intent: String,
    pub(crate) tools: Vec<String>,
    pub(crate) expected: String,
    pub(crate) risk: Risk,
    pub(crate) status: StepStatus,
    pub(crate) result: String,
}

/// Token and step budgets for one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Budget {
    pub(crate) steps_left: u32,
    pub(crate) tokens_left: u32,
}

impl Budget {
    pub(crate) fn for_lane(lane: Lane) -> Self {
        match lane {
            Lane::Answer => Self {
                steps_left: 1,
                tokens_left: 32_000,
            },
            Lane::Read => Self {
                steps_left: 8,
                tokens_left: 64_000,
            },
            Lane::ToolLoop => Self {
                steps_left: 4,
                tokens_left: 64_000,
            },
            Lane::Code => Self {
                steps_left: 8,
                tokens_left: 128_000,
            },
            Lane::PlanExecute => Self {
                steps_left: 8,
                tokens_left: 128_000,
            },
        }
    }
}

/// Pause waiting for a person to approve a plan step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pause {
    pub(crate) command_id: String,
    pub(crate) step_id: String,
    pub(crate) risk: Risk,
}

/// Control sidecar for one conversation run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RunState {
    pub(crate) workflow_id: String,
    pub(crate) lane: Lane,
    pub(crate) task_type: TaskType,
    pub(crate) success_criteria: String,
    pub(crate) verifier_id: String,
    pub(crate) plan: Vec<Step>,
    pub(crate) step_idx: u32,
    pub(crate) retries: u32,
    pub(crate) failure_signatures: Vec<String>,
    pub(crate) budget: Budget,
    pub(crate) pending_approval: Option<Pause>,
    pub(crate) notes: String,
    pub(crate) verified: bool,
    pub(crate) verify_evidence: String,
}

impl RunState {
    pub(crate) fn clear_finished(&mut self) {
        self.pending_approval = None;
        self.plan.clear();
        self.step_idx = 0;
        self.retries = 0;
        self.failure_signatures.clear();
        self.notes.clear();
    }
}

/// Caps for plan-execute retries.
pub(crate) const MAX_STEP_RETRIES: u32 = 2;
