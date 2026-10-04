//! Model-driven questions answered by an attached client.

mod broker;
mod plugin;
mod question;

#[cfg(test)]
pub(super) use broker::InputWaitError;
pub(crate) use broker::{InputAnswerError, InputBroker};
pub(crate) use plugin::UserInput;
#[cfg(test)]
pub(super) use question::InputOption;
#[cfg(test)]
pub(super) use question::parse_question;
pub(crate) use question::{ApprovalDecision, ApprovalScope, InputAnswer, InputQuestion};

#[cfg(test)]
mod tests;
