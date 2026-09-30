//! Durable background agents owned by one parent conversation.

mod coordinator;
mod plugin;

pub(crate) use coordinator::AgentCoordinator;
pub(crate) use plugin::Agents;
