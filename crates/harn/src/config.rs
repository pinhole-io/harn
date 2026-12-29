//! Process settings.
//!
//! Load order, lowest first: built-in defaults, `config.toml`, environment, then CLI flags.
//! A missing default file is fine. `HARN_CONFIG` must name a file that exists.
//! Provider keys stay in the environment. This file does not store them.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::turns::{PolicyDecision, Rule};

mod store;
pub(crate) use store::{ConfigFileStore, CoreFileUpdate, CoreSettings};

mod file_lua;
mod overlay;
mod plugin;
mod types;

#[cfg(test)]
use file_lua::configured_lua_packages;
pub(crate) use file_lua::{config_path, lua_config_dir, valid_thinking};
use file_lua::{ranged_u32, ranged_u64, read_config_text, valid_tool_rounds};
#[cfg(test)]
use overlay::from_layers;
pub(crate) use plugin::{capability_rules, valid_model};
use plugin::{set_plugins, valid_parallel};
use types::{FileAcp, FileCapabilities, FileConfig, Layers};

/// Default model. A name with no provider prefix uses OpenAI.
pub(crate) const DEFAULT_MODEL: &str = "openai:gpt-6-luna";

/// Default thinking level. Sent as `reasoning_effort`.
pub(crate) const DEFAULT_THINKING: &str = "none";

/// Default model calls in one turn.
pub(crate) const DEFAULT_MAX_TOOL_ROUNDS: u32 = 50;

/// Default ToolLoop lane budget for the built-in chat workflow.
pub(crate) const DEFAULT_TOOL_LOOP_ROUNDS: u32 = 250;

/// Default width of one orchestrate batch when config omits the value.
pub const DEFAULT_MAX_PARALLEL_AGENTS: u32 = 3;

/// Default fresh attempts after a failed swarm task.
pub const DEFAULT_TASK_RETRIES: u32 = 8;

/// Default tool rounds for one swarm task.
pub const DEFAULT_TASK_MAX_STEPS: u32 = 250;

/// Default token ceiling for one swarm task.
pub const DEFAULT_TASK_MAX_TOKENS: u32 = 1_000_000;

/// Default wall time for one swarm task, in seconds.
pub const DEFAULT_TASK_TIMEOUT_SECS: u64 = 600;

/// Default tool rounds for one swarm run.
pub const DEFAULT_RUN_MAX_STEPS: u32 = 2_000;

/// Default token ceiling for one swarm run.
pub const DEFAULT_RUN_MAX_TOKENS: u32 = 2_000_000;

/// Default wall time for one swarm run, in seconds.
pub const DEFAULT_RUN_TIMEOUT_SECS: u64 = 1_800;

/// Upper bound for `max_tool_rounds` and `tool_loop_rounds`. Zero is rejected.
const MAX_TOOL_ROUNDS_LIMIT: u32 = 10000;

/// Thinking levels accepted by config and `set_thinking`.
pub(crate) const THINKING_LEVELS: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

const DEFAULT_LISTEN: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 4097);
const MAX_CONFIG_BYTES: usize = 64 * 1024;
const MAX_MODEL_LEN: usize = 256;
const FILE_NAME: &str = "config.toml";

/// Listen address and model name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Loopback socket the server binds.
    pub listen: SocketAddr,
    /// Model ref passed to SuperGlue.
    pub model: String,
    /// Plugin ids to enable, in call order.
    pub plugins: Vec<String>,
    /// Thinking level sent as `reasoning_effort`.
    pub thinking: String,
    /// Maximum model calls in one turn, including tool follow-ups.
    pub max_tool_rounds: u32,
    /// Tool rounds allowed in the chat ToolLoop lane.
    pub tool_loop_rounds: u32,
    /// Host program names the sandbox broker may run. `docker` is the only name.
    pub host_bins: Vec<String>,
    /// Run the shell tool as the server user. Destructive commands still ask.
    pub shell_host: bool,
    /// `single` lets the lead start a sub-agent. `orchestrate` spawns on a work lane.
    pub coordination: CoordinationMode,
    /// Caps for an orchestrate run. A swarm spends many times one chat.
    pub swarm: SwarmLimits,
    /// Rules for model-triggered tool capabilities.
    pub capabilities: CapabilityConfig,
    /// Non-sensitive plugin values loaded from `config.toml`.
    pub(crate) plugin_settings: crate::turns::PluginSettings,
    /// ACP editor delegation. On unless the file sets it off.
    pub acp: AcpConfig,
    /// File that owns the persistent layer.
    pub(crate) file_path: Option<PathBuf>,
    /// Directory that holds `config.lua`, middleware, and automations.
    pub(crate) lua_dir: Option<PathBuf>,
    /// Opted-in package directories. Canonical paths. A symlink is rejected.
    pub(crate) lua_packages: Vec<PathBuf>,
    /// Rules from `harn.permissions` in the user directory.
    pub(crate) lua_permissions: harn_lua::PermissionSpec,
    /// Rules from `harn.permissions` in opted-in packages.
    pub(crate) lua_package_permissions: harn_lua::PermissionSpec,
    /// Merged role, prompt, and check values. Empty keeps the Rust defaults.
    pub(crate) lua_policy: harn_lua::PolicySpec,
}

/// ACP settings. Editor tools are available. A conversation uses them only when an editor offers them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpConfig {
    /// Let a conversation use the editor filesystem, terminal, and MCP servers.
    ///
    /// Those calls run outside bubblewrap. The approval gate still runs.
    /// `client://` and `mcp://` need an exact rule. `skip_approvals` does not cover them.
    /// A standalone conversation has no editor offer, so its tools stay in bubblewrap.
    /// Set this to `false` to keep editor sessions in bubblewrap too.
    pub delegate_client_capabilities: bool,
}

impl Default for AcpConfig {
    fn default() -> Self {
        Self {
            delegate_client_capabilities: true,
        }
    }
}

/// Capability rules applied before a model-triggered tool runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CapabilityConfig {
    /// Ordered rules. The last matching rule wins.
    pub rules: Vec<CapabilityRule>,
    /// Allow every tool call without rules or prompts, in interactive and unattended turns.
    /// Path containment and the sandbox still apply.
    pub skip_approvals: bool,
}

/// One bounded capability rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityRule {
    /// Exact tool name or `*`.
    pub tool: String,
    /// Exact resource, `*`, or a trailing `/**` prefix.
    pub resource: String,
    /// `allow`, `ask`, or `deny`.
    pub decision: String,
}

/// Explicit CLI values. `None` means the flag was omitted.
#[derive(Clone, Copy, Debug, Default)]
pub struct CliOverrides<'a> {
    /// `--host` value.
    pub host: Option<&'a str>,
    /// `--port` value.
    pub port: Option<u16>,
    /// `--model` value.
    pub model: Option<&'a str>,
}

/// Failure while loading settings.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("failed to read config: {0}")]
    Read(String),
    /// `HARN_CONFIG` names a file that is not there.
    #[error("config file is missing")]
    Missing,
    /// The file is larger than the cap.
    #[error("config file is too large")]
    TooLarge,
    /// The file is not valid TOML, or it has an unknown key.
    #[error("config file is invalid: {0}")]
    Invalid(String),
    /// The listen value is not an IP socket address.
    #[error("invalid bind address")]
    InvalidAddress,
    /// The listen address is not loopback.
    #[error("bind address is not loopback")]
    NotLoopback,
    /// The model name is empty or has spaces or control characters.
    #[error("invalid model")]
    InvalidModel,
    /// A plugin id is empty, too long, or repeated.
    #[error("invalid plugin")]
    InvalidPlugin,
    /// `HARN_PLUGINS` replaces the file list at startup.
    #[error("HARN_PLUGINS overrides the plugin list")]
    PluginListFromEnvironment,
    /// `agents`, `dispatcher`, or `porque` is on without `sessions`.
    #[error("sessions stays on while agents, dispatcher, or porque is on")]
    PluginNeedsSessions,
    /// The thinking level is not one of the known names.
    #[error("invalid thinking level")]
    InvalidThinking,
    /// The tool-round limit is zero or above the cap.
    #[error("invalid max tool rounds")]
    InvalidToolRounds,
    /// The ToolLoop lane budget is zero or above the cap.
    #[error("invalid tool loop rounds")]
    InvalidToolLoopRounds,
    /// A host program name is unknown, repeated, or not a base name.
    #[error("invalid host bin")]
    InvalidHostBin,
    /// `shell_host` is not a boolean value.
    #[error("invalid shell host")]
    InvalidShellHost,
    /// Capability rules are malformed or exceed their limits.
    #[error("invalid capability rules")]
    InvalidCapabilities,
    /// No file location is available for persistent settings.
    #[error("config file path is unavailable")]
    PathUnavailable,
    /// A config update could not be persisted.
    #[error("failed to write config: {0}")]
    Write(String),
    /// `config.lua` failed to load.
    #[error("lua config is invalid: {0}")]
    Lua(String),
    /// `coordination` is not `single` or `orchestrate`.
    #[error("invalid coordination mode")]
    InvalidCoordination,
    /// `max_parallel_agents` is zero or does not fit in `u32`.
    #[error("invalid parallel agent cap")]
    InvalidParallelAgents,
    /// A swarm step, token, time, or retry cap is outside its range.
    #[error("invalid swarm limit")]
    InvalidSwarmLimit,
}

/// Who does the work on a user turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoordinationMode {
    /// The lead can start a sub-agent. A child agent cannot.
    Single,
    /// The primary agent spawns a child when the lane is work.
    Orchestrate,
}

impl CoordinationMode {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "single" => Some(Self::Single),
            "orchestrate" => Some(Self::Orchestrate),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Orchestrate => "orchestrate",
        }
    }
}

impl From<jig::CoordinationMode> for CoordinationMode {
    fn from(mode: jig::CoordinationMode) -> Self {
        match mode {
            jig::CoordinationMode::Single => Self::Single,
            jig::CoordinationMode::Orchestrate => Self::Orchestrate,
        }
    }
}

impl From<CoordinationMode> for jig::CoordinationMode {
    fn from(mode: CoordinationMode) -> Self {
        match mode {
            CoordinationMode::Single => Self::Single,
            CoordinationMode::Orchestrate => Self::Orchestrate,
        }
    }
}

/// One numeric swarm cap stored in the config file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SwarmLimitField {
    MaxParallel,
    TaskRetries,
    TaskMaxSteps,
    TaskMaxTokens,
    TaskTimeout,
    RunMaxSteps,
    RunMaxTokens,
    RunTimeout,
}

pub(crate) fn validate_swarm_limit(field: SwarmLimitField, value: u64) -> Result<u64, ConfigError> {
    match field {
        SwarmLimitField::MaxParallel => valid_parallel(value)
            .map(u64::from)
            .ok_or(ConfigError::InvalidParallelAgents),
        SwarmLimitField::TaskRetries => ranged_u32(value, 0, 8).map(u64::from),
        SwarmLimitField::TaskMaxSteps => ranged_u32(value, 1, MAX_TOOL_ROUNDS_LIMIT).map(u64::from),
        SwarmLimitField::TaskMaxTokens => ranged_u32(value, 1, 1_000_000).map(u64::from),
        SwarmLimitField::TaskTimeout => ranged_u64(value, 1, 86_400),
        SwarmLimitField::RunMaxSteps => ranged_u32(value, 1, MAX_TOOL_ROUNDS_LIMIT).map(u64::from),
        SwarmLimitField::RunMaxTokens => ranged_u32(value, 1, 2_000_000).map(u64::from),
        SwarmLimitField::RunTimeout => ranged_u64(value, 1, 86_400),
    }
}

/// Per-task and per-run ceilings for an orchestrate run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwarmLimits {
    /// Tasks started together. Config sets the width. The minimum is 1.
    pub max_parallel_agents: u32,
    /// Fresh attempts after a failed task.
    pub task_retries: u32,
    /// Tool rounds for one task.
    pub task_max_steps: u32,
    /// Token ceiling for one task.
    pub task_max_tokens: u32,
    /// Wall time for one task, in seconds.
    pub task_timeout_secs: u64,
    /// Tool rounds for one run.
    pub run_max_steps: u32,
    /// Token ceiling for one run.
    pub run_max_tokens: u32,
    /// Wall time for one run, in seconds.
    pub run_timeout_secs: u64,
}

impl Default for SwarmLimits {
    fn default() -> Self {
        Self {
            max_parallel_agents: DEFAULT_MAX_PARALLEL_AGENTS,
            task_retries: DEFAULT_TASK_RETRIES,
            task_max_steps: DEFAULT_TASK_MAX_STEPS,
            task_max_tokens: DEFAULT_TASK_MAX_TOKENS,
            task_timeout_secs: DEFAULT_TASK_TIMEOUT_SECS,
            run_max_steps: DEFAULT_RUN_MAX_STEPS,
            run_max_tokens: DEFAULT_RUN_MAX_TOKENS,
            run_timeout_secs: DEFAULT_RUN_TIMEOUT_SECS,
        }
    }
}

#[cfg(test)]
mod tests;
