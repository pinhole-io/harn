//! Durable background agents owned by one parent conversation.

mod coordinator;
mod plugin;
mod swarm;

pub(crate) use coordinator::AgentCoordinator;
pub(crate) use plugin::Agents;
