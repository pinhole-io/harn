//! Coding-agent data the host loads.
//!
//! The host runs any [`crate::turns::AgentSpec`]. This module is the Harn coding agent.

mod catalog;
mod code_graph;
mod drivers;
mod merge;
mod plan_graph;
mod verify;

pub(crate) use code_graph::host_client;
pub(crate) use verify::register as register_verifiers;

#[cfg(test)]
pub(crate) use catalog::HARN_PROMPT;
pub(crate) use catalog::{
    EXPLORER, EXPLORER_ID, GENERIC, GENERIC_ID, HARN, IMPLEMENTER, REVIEWER, TESTER, get,
    spec_for_disk_role,
};
pub(crate) use drivers::drivers;
