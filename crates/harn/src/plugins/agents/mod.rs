//! Durable background agents owned by one parent conversation.

mod commit;
mod coordinator;
mod launch;
mod manage;
mod orchestrate;
mod plugin;
mod swarm;

pub(crate) use coordinator::AgentCoordinator;
pub(crate) use orchestrate::run_orchestrate;
pub(crate) use plugin::Agents;
#[cfg(test)]
pub(crate) use swarm::{Role, RunStatus, SwarmRun, load_run};
