//! Agent definitions live in `jig`. Harn keeps the server wiring.

pub(crate) use jig::agent::{
    AgentSpec, ChildAgent, CoordinationSource, DoneCheck, RoundBudget, ToolPolicy, ToolSet,
};
