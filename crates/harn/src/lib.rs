//! Harn server.
//!
//! The server keeps isolated conversation runtimes and optional plugin-owned state.
//! Clients attach to the server.

pub mod acp;
pub mod behavior;
mod client;
mod config;
/// Example clients that use Harn.
pub mod examples;
pub mod habits;
#[cfg(feature = "ideas")]
pub mod ideas;
mod plan_wire;
mod plugins;
mod prompting;
pub mod runtime;
mod server;
mod turns;
mod utilities;

pub use config::{CliOverrides, Config, ConfigError};
pub use prompting::{
    PromptRule, RuleMode, RuleWriteError, delete_prompt_rule, list_prompt_rules, put_prompt_rule,
};
pub use turns::{PluginReport, PluginStatus, plugin_report};

pub use client::{
    ClientError, DEFAULT_SOURCE, SkillTierArg, consume_conversation_event, consume_event,
    create_conversation, delete_skill, fetch_conversation, fetch_info, fetch_session, fetch_skill,
    fetch_skills, follow_events, list_conversations, parse_meta, post_branch, post_cancel,
    post_compact, post_conversation_answer_text, post_conversation_cancel,
    post_conversation_set_model, post_conversation_set_thinking, post_conversation_submit,
    post_fork, post_hello, post_new_session, post_ping, post_send, post_skill, post_submit,
    put_skill,
};
pub use server::{BindError, ServeError, parse_bind, serve, serve_config, serve_leased_config};
pub(crate) use utilities::fault;
pub use utilities::observe::init_tracing;

#[cfg(test)]
mod tests;
