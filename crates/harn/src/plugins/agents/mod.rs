//! Durable background agents owned by one parent conversation.

mod commit;
mod coordinator;
mod dependencies;
mod launch;
mod manage;
mod orchestrate;
mod orchestrate_graph;
mod plugin;
mod swarm;

pub(crate) use coordinator::AgentCoordinator;
pub(crate) use orchestrate::run_orchestrate;
pub(crate) use plugin::Agents;
#[cfg(test)]
pub(crate) use swarm::worktree_prefix;
#[cfg(test)]
pub(crate) use swarm::{Role, RunStatus, SwarmRun, integration_branch_name, load_run};
