//! Model-driven questions answered by an attached client.

mod broker;
mod plugin;
mod question;

#[cfg(test)]
pub(super) use broker::InputWaitError;
pub(crate) use broker::{InputAnswerError, InputBroker};
pub(crate) use plugin::UserInput;
#[cfg(test)]
pub(super) use question::parse_question;
#[cfg(test)]
pub(super) use question::{InputAnswer, InputOption, InputQuestion};

#[cfg(test)]
mod tests;
