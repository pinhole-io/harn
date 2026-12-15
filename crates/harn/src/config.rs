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
pub const DEFAULT_TASK_RETRIES: u32 = 2;

/// Default tool rounds for one swarm task.
pub const DEFAULT_TASK_MAX_STEPS: u32 = 10_000;

/// Default token ceiling for one swarm task.
pub const DEFAULT_TASK_MAX_TOKENS: u32 = 1_000_000;

/// Default wall time for one swarm task, in seconds.
pub const DEFAULT_TASK_TIMEOUT_SECS: u64 = 86_400;

/// Default tool rounds for one swarm run.
pub const DEFAULT_RUN_MAX_STEPS: u32 = 10_000;

/// Default token ceiling for one swarm run.
pub const DEFAULT_RUN_MAX_TOKENS: u32 = 2_000_000;

/// Default wall time for one swarm run, in seconds.
pub const DEFAULT_RUN_TIMEOUT_SECS: u64 = 86_400;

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

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    listen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plugins: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tool_rounds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_loop_rounds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host_bins: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shell_host: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    coordination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_parallel_agents: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_retries: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_max_steps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_max_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_timeout_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_max_steps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_max_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_timeout_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capabilities: Option<FileCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plugin_settings: Option<crate::turns::PluginSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    acp: Option<FileAcp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lua_packages: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct FileAcp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delegate_client_capabilities: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct FileCapabilities {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rules: Vec<FileCapabilityRule>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    skip_approvals: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct FileCapabilityRule {
    tool: String,
    resource: String,
    decision: String,
}

struct Layers<'a> {
    file: Option<&'a str>,
    listen_env: Option<&'a str>,
    model_env: Option<&'a str>,
    host: Option<&'a str>,
    port: Option<u16>,
    model: Option<&'a str>,
    plugins_env: Option<&'a str>,
    thinking_env: Option<&'a str>,
    tool_rounds_env: Option<&'a str>,
    tool_loop_rounds_env: Option<&'a str>,
    host_bins_env: Option<&'a str>,
    shell_host_env: Option<&'a str>,
    coordination_env: Option<&'a str>,
    max_parallel_env: Option<&'a str>,
    task_retries_env: Option<&'a str>,
    task_max_steps_env: Option<&'a str>,
    task_max_tokens_env: Option<&'a str>,
    task_timeout_env: Option<&'a str>,
    run_max_steps_env: Option<&'a str>,
    run_max_tokens_env: Option<&'a str>,
    run_timeout_env: Option<&'a str>,
    lua: Option<&'a harn_lua::ConfigOverlay>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: DEFAULT_LISTEN,
            model: DEFAULT_MODEL.to_string(),
            plugins: {
                let mut plugins = vec![
                    crate::plugins::tools_core::ID.to_string(),
                    crate::plugins::fetch::ID.to_string(),
                    crate::plugins::plan::ID.to_string(),
                    crate::plugins::skills::ID.to_string(),
                    "sessions".to_string(),
                ];
                #[cfg(feature = "keel")]
                plugins.push(crate::plugins::keel::ID.to_string());
                plugins.extend([
                    "user-input".to_string(),
                    crate::plugins::processes::ID.to_string(),
                    "agents".to_string(),
                    crate::plugins::dispatcher::ID.to_string(),
                    "lua".to_string(),
                ]);
                plugins
            },
            thinking: DEFAULT_THINKING.to_string(),
            max_tool_rounds: DEFAULT_MAX_TOOL_ROUNDS,
            tool_loop_rounds: DEFAULT_TOOL_LOOP_ROUNDS,
            host_bins: vec!["docker".to_string()],
            shell_host: false,
            coordination: CoordinationMode::Single,
            swarm: SwarmLimits::default(),
            capabilities: CapabilityConfig::default(),
            plugin_settings: crate::turns::PluginSettings::new(),
            acp: AcpConfig::default(),
            file_path: None,
            lua_dir: None,
            lua_packages: Vec::new(),
            lua_permissions: harn_lua::PermissionSpec::default(),
            lua_package_permissions: harn_lua::PermissionSpec::default(),
            lua_policy: harn_lua::PolicySpec::default(),
        }
    }
}

impl Config {
    /// `http://` plus the listen address.
    pub fn url(&self) -> String {
        format!("http://{}", self.listen)
    }

    /// Load defaults, the config file, the environment, then `overrides`.
    pub fn load(overrides: CliOverrides<'_>) -> Result<Self, ConfigError> {
        let explicit = env_nonempty("HARN_CONFIG");
        let xdg = env_nonempty("XDG_CONFIG_HOME");
        let home = env_nonempty("HOME");
        let required = explicit.is_some();
        let path = config_path(explicit.as_deref(), xdg.as_deref(), home.as_deref());
        let file = match &path {
            Some(path) => read_config_text(path, required)?,
            None => None,
        };
        let listen_env = env_nonempty("HARN_LISTEN");
        let model_env = env_nonempty("HARN_MODEL");
        let plugins_env = env_nonempty("HARN_PLUGINS");
        let thinking_env = env_nonempty("HARN_THINKING");
        let tool_rounds_env = env_nonempty("HARN_MAX_TOOL_ROUNDS");
        let tool_loop_rounds_env = env_nonempty("HARN_TOOL_LOOP_ROUNDS");
        let host_bins_env = env_nonempty("HARN_HOST_BINS");
        let shell_host_env = env_nonempty("HARN_SHELL_HOST");
        let coordination_env = env_nonempty("HARN_COORDINATION");
        let max_parallel_env = env_nonempty("HARN_MAX_PARALLEL_AGENTS");
        let task_retries_env = env_nonempty("HARN_TASK_RETRIES");
        let task_max_steps_env = env_nonempty("HARN_TASK_MAX_STEPS");
        let task_max_tokens_env = env_nonempty("HARN_TASK_MAX_TOKENS");
        let task_timeout_env = env_nonempty("HARN_TASK_TIMEOUT_SECS");
        let run_max_steps_env = env_nonempty("HARN_RUN_MAX_STEPS");
        let run_max_tokens_env = env_nonempty("HARN_RUN_MAX_TOKENS");
        let run_timeout_env = env_nonempty("HARN_RUN_TIMEOUT_SECS");
        let lua_explicit = env_nonempty("HARN_LUA_DIR");
        let lua_dir = lua_config_dir(lua_explicit.as_deref(), xdg.as_deref(), home.as_deref());
        let package_env = env_nonempty("HARN_LUA_PACKAGES");
        let lua_packages = configured_lua_packages(file.as_deref(), package_env.as_deref())?;
        let mut lua_dirs = Vec::new();
        match &lua_dir {
            Some(dir) => lua_dirs.push(dir.clone()),
            None if !lua_packages.is_empty() => lua_dirs.push(PathBuf::new()),
            None => {}
        }
        lua_dirs.extend(lua_packages.iter().cloned());
        let snapshot = if lua_dirs.iter().any(|dir| harn_lua::has_sources(dir)) {
            harn_lua::load_tree(&lua_dirs)
                .map_err(|error| ConfigError::Lua(crate::fault::sanitize(&error.to_string())))?
        } else {
            None
        };
        let mut config = from_layers(Layers {
            file: file.as_deref(),
            listen_env: listen_env.as_deref(),
            model_env: model_env.as_deref(),
            host: overrides.host,
            port: overrides.port,
            model: overrides.model,
            plugins_env: plugins_env.as_deref(),
            thinking_env: thinking_env.as_deref(),
            tool_rounds_env: tool_rounds_env.as_deref(),
            tool_loop_rounds_env: tool_loop_rounds_env.as_deref(),
            host_bins_env: host_bins_env.as_deref(),
            shell_host_env: shell_host_env.as_deref(),
            coordination_env: coordination_env.as_deref(),
            max_parallel_env: max_parallel_env.as_deref(),
            task_retries_env: task_retries_env.as_deref(),
            task_max_steps_env: task_max_steps_env.as_deref(),
            task_max_tokens_env: task_max_tokens_env.as_deref(),
            task_timeout_env: task_timeout_env.as_deref(),
            run_max_steps_env: run_max_steps_env.as_deref(),
            run_max_tokens_env: run_max_tokens_env.as_deref(),
            run_timeout_env: run_timeout_env.as_deref(),
            lua: snapshot.as_ref().map(|shot| &shot.overlay),
        })?;
        config.file_path = path;
        config.lua_dir = lua_dir;
        config.lua_packages = lua_packages;
        if let Some(shot) = snapshot {
            config.lua_permissions = shot.permissions;
            config.lua_package_permissions = shot.package_permissions;
            config.lua_policy = harn_lua::PolicySpec::merge(shot.policy, shot.package_policy)
                .map_err(|error| ConfigError::Lua(crate::fault::sanitize(&error.to_string())))?;
        }
        Ok(config)
    }

    /// User Lua directory. Package directories are not included.
    pub fn user_lua_dir(&self) -> Option<&Path> {
        self.lua_dir.as_deref()
    }

    /// User directory first, then each opted-in package.
    ///
    /// An empty first path keeps a package from becoming the user layer.
    pub fn lua_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        match &self.lua_dir {
            Some(dir) => dirs.push(dir.clone()),
            None if !self.lua_packages.is_empty() => dirs.push(PathBuf::new()),
            None => {}
        }
        dirs.extend(self.lua_packages.iter().cloned());
        dirs
    }

    /// Load a synchronized writer for the file layer.
    pub(crate) fn file_store(&self) -> Result<ConfigFileStore, ConfigError> {
        let path = self.file_path.clone().ok_or(ConfigError::PathUnavailable)?;
        ConfigFileStore::load(path)
    }
}

fn from_layers(layers: Layers<'_>) -> Result<Config, ConfigError> {
    let mut config = Config::default();
    if let Some(text) = layers.file {
        apply_file(&mut config, text)?;
    }
    if let Some(overlay) = layers.lua {
        apply_overlay(&mut config, overlay)?;
    }
    if let Some(value) = layers.listen_env {
        apply_listen(&mut config.listen, value, true)?;
    }
    if let Some(value) = layers.model_env {
        apply_model(&mut config.model, value, true)?;
    }
    if let Some(value) = layers.plugins_env {
        apply_plugin_list(&mut config.plugins, value, true)?;
    }
    if let Some(value) = layers.thinking_env {
        apply_thinking(&mut config.thinking, value, true)?;
    }
    if let Some(value) = layers.tool_rounds_env {
        apply_tool_rounds(&mut config.max_tool_rounds, value, true)?;
    }
    if let Some(value) = layers.tool_loop_rounds_env {
        apply_tool_loop_rounds(&mut config.tool_loop_rounds, value, true)?;
    }
    if let Some(value) = layers.host_bins_env {
        apply_host_bin_list(&mut config.host_bins, value, true)?;
    }
    if let Some(value) = layers.shell_host_env {
        apply_shell_host(&mut config.shell_host, value)?;
    }
    if let Some(value) = layers.coordination_env {
        apply_coordination(&mut config.coordination, value)?;
    }
    if let Some(value) = layers.max_parallel_env {
        apply_parallel(&mut config.swarm.max_parallel_agents, value)?;
    }
    apply_swarm_env(&mut config.swarm, &layers)?;
    apply_cli(&mut config, layers.host, layers.port, layers.model)?;
    Ok(config)
}

fn apply_file(config: &mut Config, text: &str) -> Result<(), ConfigError> {
    let file: FileConfig =
        toml::from_str(text).map_err(|err| ConfigError::Invalid(crate::fault::safe_error(&err)))?;
    apply_swarm_file(&mut config.swarm, &file)?;
    if let Some(value) = file.listen {
        apply_listen(&mut config.listen, &value, false)?;
    }
    if let Some(value) = file.model {
        apply_model(&mut config.model, &value, false)?;
    }
    if let Some(value) = file.plugins {
        set_plugins(&mut config.plugins, &value)?;
    }
    if let Some(value) = file.thinking {
        apply_thinking(&mut config.thinking, &value, false)?;
    }
    if let Some(value) = file.max_tool_rounds {
        config.max_tool_rounds = valid_tool_rounds(value).ok_or(ConfigError::InvalidToolRounds)?;
    }
    if let Some(value) = file.tool_loop_rounds {
        config.tool_loop_rounds =
            valid_tool_rounds(value).ok_or(ConfigError::InvalidToolLoopRounds)?;
    }
    if let Some(names) = file.host_bins {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        set_host_bins(&mut config.host_bins, &refs)?;
    }
    if let Some(value) = file.shell_host {
        config.shell_host = value;
    }
    if let Some(value) = file.coordination {
        apply_coordination(&mut config.coordination, &value)?;
    }
    if let Some(value) = file.max_parallel_agents {
        config.swarm.max_parallel_agents =
            valid_parallel(value).ok_or(ConfigError::InvalidParallelAgents)?;
    }
    if let Some(capabilities) = file.capabilities {
        config.capabilities = parse_capabilities(capabilities)?;
    }
    if let Some(plugin_settings) = file.plugin_settings {
        config.plugin_settings = plugin_settings;
    }
    if let Some(value) = file.acp.and_then(|acp| acp.delegate_client_capabilities) {
        config.acp.delegate_client_capabilities = value;
    }
    Ok(())
}

fn apply_overlay(
    config: &mut Config,
    overlay: &harn_lua::ConfigOverlay,
) -> Result<(), ConfigError> {
    if let Some(value) = &overlay.listen {
        apply_listen(&mut config.listen, value, false)?;
    }
    if let Some(value) = &overlay.model {
        apply_model(&mut config.model, value, false)?;
    }
    if let Some(value) = &overlay.plugins {
        set_plugins(&mut config.plugins, value)?;
    }
    if let Some(value) = &overlay.thinking {
        apply_thinking(&mut config.thinking, value, false)?;
    }
    if let Some(value) = overlay.max_tool_rounds {
        config.max_tool_rounds =
            valid_tool_rounds(u64::from(value)).ok_or(ConfigError::InvalidToolRounds)?;
    }
    if let Some(value) = overlay.tool_loop_rounds {
        config.tool_loop_rounds =
            valid_tool_rounds(u64::from(value)).ok_or(ConfigError::InvalidToolLoopRounds)?;
    }
    if let Some(names) = &overlay.host_bins {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        set_host_bins(&mut config.host_bins, &refs)?;
    }
    if let Some(value) = overlay.shell_host {
        config.shell_host = value;
    }
    if let Some(value) = &overlay.coordination {
        apply_coordination(&mut config.coordination, value)?;
    }
    for (plugin, values) in &overlay.plugin_settings {
        let slot = config.plugin_settings.entry(plugin.clone()).or_default();
        for (key, value) in values {
            slot.insert(key.clone(), plugin_setting(value));
        }
    }
    Ok(())
}

fn plugin_setting(value: &harn_lua::SettingValue) -> crate::turns::PluginSettingValue {
    match value {
        harn_lua::SettingValue::Bool(value) => crate::turns::PluginSettingValue::Boolean(*value),
        harn_lua::SettingValue::Int(value) => crate::turns::PluginSettingValue::Integer(*value),
        harn_lua::SettingValue::Text(value) => {
            crate::turns::PluginSettingValue::Text(value.clone())
        }
    }
}

fn parse_capabilities(value: FileCapabilities) -> Result<CapabilityConfig, ConfigError> {
    if value.rules.len() > 128 {
        return Err(ConfigError::InvalidCapabilities);
    }
    let mut rules = Vec::with_capacity(value.rules.len());
    for rule in value.rules {
        if rule.tool.is_empty()
            || rule.tool.len() > 64
            || rule.resource.is_empty()
            || rule.resource.len() > 512
            || !matches!(rule.decision.as_str(), "allow" | "ask" | "deny")
        {
            return Err(ConfigError::InvalidCapabilities);
        }
        rules.push(CapabilityRule {
            tool: rule.tool,
            resource: rule.resource,
            decision: rule.decision,
        });
    }
    Ok(CapabilityConfig {
        rules,
        skip_approvals: value.skip_approvals,
    })
}

pub(crate) fn capability_rules(config: &CapabilityConfig) -> Vec<Rule> {
    config
        .rules
        .iter()
        .filter_map(|rule| {
            let decision = match rule.decision.as_str() {
                "allow" => PolicyDecision::Allow,
                "ask" => PolicyDecision::Ask,
                "deny" => PolicyDecision::Deny,
                _ => return None,
            };
            Some(Rule {
                tool: rule.tool.clone(),
                resource: rule.resource.clone(),
                decision,
            })
        })
        .collect()
}

fn apply_cli(
    config: &mut Config,
    host: Option<&str>,
    port: Option<u16>,
    model: Option<&str>,
) -> Result<(), ConfigError> {
    if host.is_some() || port.is_some() {
        let fallback_host = config.listen.ip().to_string();
        let host = host.unwrap_or(fallback_host.as_str()).trim();
        if host.is_empty() {
            return Err(ConfigError::InvalidAddress);
        }
        let port = port.unwrap_or(config.listen.port());
        config.listen = crate::server::parse_bind(host, port).map_err(|err| match err {
            crate::server::BindError::InvalidAddress => ConfigError::InvalidAddress,
            crate::server::BindError::NotLoopback => ConfigError::NotLoopback,
        })?;
    }
    if let Some(value) = model {
        apply_model(&mut config.model, value, false)?;
    }
    Ok(())
}

fn apply_listen(
    slot: &mut SocketAddr,
    value: &str,
    empty_means_unset: bool,
) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        if empty_means_unset {
            return Ok(());
        }
        return Err(ConfigError::InvalidAddress);
    }
    let addr: SocketAddr = value.parse().map_err(|_| ConfigError::InvalidAddress)?;
    if !addr.ip().is_loopback() {
        return Err(ConfigError::NotLoopback);
    }
    *slot = addr;
    Ok(())
}

fn apply_model(slot: &mut String, value: &str, empty_means_unset: bool) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        if empty_means_unset {
            return Ok(());
        }
        return Err(ConfigError::InvalidModel);
    }
    if !valid_model(value) {
        return Err(ConfigError::InvalidModel);
    }
    *slot = value.to_string();
    Ok(())
}

fn apply_thinking(
    slot: &mut String,
    value: &str,
    empty_means_unset: bool,
) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        if empty_means_unset {
            return Ok(());
        }
        return Err(ConfigError::InvalidThinking);
    }
    let Some(level) = valid_thinking(value) else {
        return Err(ConfigError::InvalidThinking);
    };
    *slot = level;
    Ok(())
}

fn apply_tool_rounds(
    slot: &mut u32,
    value: &str,
    empty_means_unset: bool,
) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        if empty_means_unset {
            return Ok(());
        }
        return Err(ConfigError::InvalidToolRounds);
    }
    let parsed: u64 = value.parse().map_err(|_| ConfigError::InvalidToolRounds)?;
    *slot = valid_tool_rounds(parsed).ok_or(ConfigError::InvalidToolRounds)?;
    Ok(())
}

fn apply_coordination(slot: &mut CoordinationMode, value: &str) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    *slot = CoordinationMode::parse(value).ok_or(ConfigError::InvalidCoordination)?;
    Ok(())
}

fn apply_parallel(slot: &mut u32, value: &str) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    let parsed: u64 = value
        .parse()
        .map_err(|_| ConfigError::InvalidParallelAgents)?;
    *slot = valid_parallel(parsed).ok_or(ConfigError::InvalidParallelAgents)?;
    Ok(())
}

fn valid_parallel(value: u64) -> Option<u32> {
    let width = u32::try_from(value).ok()?;
    (width >= 1).then_some(width)
}

fn apply_swarm_file(limits: &mut SwarmLimits, file: &FileConfig) -> Result<(), ConfigError> {
    if let Some(value) = file.task_retries {
        limits.task_retries = ranged_u32(value, 0, 8)?;
    }
    if let Some(value) = file.task_max_steps {
        limits.task_max_steps = ranged_u32(value, 1, MAX_TOOL_ROUNDS_LIMIT)?;
    }
    if let Some(value) = file.task_max_tokens {
        limits.task_max_tokens = ranged_u32(value, 1, 1_000_000)?;
    }
    if let Some(value) = file.task_timeout_secs {
        limits.task_timeout_secs = ranged_u64(value, 1, 86_400)?;
    }
    if let Some(value) = file.run_max_steps {
        limits.run_max_steps = ranged_u32(value, 1, MAX_TOOL_ROUNDS_LIMIT)?;
    }
    if let Some(value) = file.run_max_tokens {
        limits.run_max_tokens = ranged_u32(value, 1, 2_000_000)?;
    }
    if let Some(value) = file.run_timeout_secs {
        limits.run_timeout_secs = ranged_u64(value, 1, 86_400)?;
    }
    Ok(())
}

fn apply_swarm_env(limits: &mut SwarmLimits, layers: &Layers<'_>) -> Result<(), ConfigError> {
    if let Some(value) = layers.task_retries_env {
        apply_ranged_u32(&mut limits.task_retries, value, 0, 8)?;
    }
    if let Some(value) = layers.task_max_steps_env {
        apply_ranged_u32(&mut limits.task_max_steps, value, 1, MAX_TOOL_ROUNDS_LIMIT)?;
    }
    if let Some(value) = layers.task_max_tokens_env {
        apply_ranged_u32(&mut limits.task_max_tokens, value, 1, 1_000_000)?;
    }
    if let Some(value) = layers.task_timeout_env {
        apply_ranged_u64(&mut limits.task_timeout_secs, value, 1, 86_400)?;
    }
    if let Some(value) = layers.run_max_steps_env {
        apply_ranged_u32(&mut limits.run_max_steps, value, 1, MAX_TOOL_ROUNDS_LIMIT)?;
    }
    if let Some(value) = layers.run_max_tokens_env {
        apply_ranged_u32(&mut limits.run_max_tokens, value, 1, 2_000_000)?;
    }
    if let Some(value) = layers.run_timeout_env {
        apply_ranged_u64(&mut limits.run_timeout_secs, value, 1, 86_400)?;
    }
    Ok(())
}

fn apply_ranged_u32(slot: &mut u32, value: &str, min: u32, max: u32) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    let parsed: u64 = value.parse().map_err(|_| ConfigError::InvalidSwarmLimit)?;
    *slot = ranged_u32(parsed, min, max)?;
    Ok(())
}

fn apply_ranged_u64(slot: &mut u64, value: &str, min: u64, max: u64) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    let parsed: u64 = value.parse().map_err(|_| ConfigError::InvalidSwarmLimit)?;
    *slot = ranged_u64(parsed, min, max)?;
    Ok(())
}

fn ranged_u32(value: u64, min: u32, max: u32) -> Result<u32, ConfigError> {
    let value = u32::try_from(value).map_err(|_| ConfigError::InvalidSwarmLimit)?;
    if value < min || value > max {
        return Err(ConfigError::InvalidSwarmLimit);
    }
    Ok(value)
}

fn ranged_u64(value: u64, min: u64, max: u64) -> Result<u64, ConfigError> {
    if value < min || value > max {
        return Err(ConfigError::InvalidSwarmLimit);
    }
    Ok(value)
}

fn apply_tool_loop_rounds(
    slot: &mut u32,
    value: &str,
    empty_means_unset: bool,
) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        if empty_means_unset {
            return Ok(());
        }
        return Err(ConfigError::InvalidToolLoopRounds);
    }
    let parsed: u64 = value
        .parse()
        .map_err(|_| ConfigError::InvalidToolLoopRounds)?;
    *slot = valid_tool_rounds(parsed).ok_or(ConfigError::InvalidToolLoopRounds)?;
    Ok(())
}

fn valid_tool_rounds(value: u64) -> Option<u32> {
    let rounds = u32::try_from(value).ok()?;
    if rounds == 0 || rounds > MAX_TOOL_ROUNDS_LIMIT {
        return None;
    }
    Some(rounds)
}

/// A known thinking level, stored in lowercase. A long value is rejected before it is copied.
pub(crate) fn valid_thinking(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() > 16 {
        return None;
    }
    let level = value.to_ascii_lowercase();
    if THINKING_LEVELS.contains(&level.as_str()) {
        Some(level)
    } else {
        None
    }
}

fn apply_plugin_list(
    slot: &mut Vec<String>,
    value: &str,
    empty_means_unset: bool,
) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        if empty_means_unset {
            return Ok(());
        }
        return Err(ConfigError::InvalidPlugin);
    }
    let ids: Vec<String> = value
        .split(',')
        .map(|piece| piece.trim().to_string())
        .collect();
    set_plugins(slot, &ids)
}

fn apply_shell_host(slot: &mut bool, value: &str) -> Result<(), ConfigError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => {
            *slot = true;
            Ok(())
        }
        "false" | "0" | "no" => {
            *slot = false;
            Ok(())
        }
        _ => Err(ConfigError::InvalidShellHost),
    }
}

fn apply_host_bin_list(
    slot: &mut Vec<String>,
    value: &str,
    empty_means_unset: bool,
) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        if empty_means_unset {
            return Ok(());
        }
        return Err(ConfigError::InvalidHostBin);
    }
    let names: Vec<&str> = value.split(',').map(str::trim).collect();
    if names.iter().any(|name| name.is_empty()) {
        return Err(ConfigError::InvalidHostBin);
    }
    set_host_bins(slot, &names)
}

fn set_host_bins(slot: &mut Vec<String>, names: &[&str]) -> Result<(), ConfigError> {
    let bins = harn_sandbox::HostBins::parse(names.iter().copied())
        .map_err(|_| ConfigError::InvalidHostBin)?;
    *slot = bins.names().to_vec();
    Ok(())
}

fn set_plugins(slot: &mut Vec<String>, ids: &[String]) -> Result<(), ConfigError> {
    if ids.len() > crate::turns::MAX_PLUGINS {
        return Err(ConfigError::InvalidPlugin);
    }
    let mut seen = Vec::with_capacity(ids.len());
    for id in ids {
        if !crate::turns::valid_plugin_id(id) || seen.iter().any(|item| item == id) {
            return Err(ConfigError::InvalidPlugin);
        }
        seen.push(id.clone());
    }
    if seen
        .iter()
        .any(|id| matches!(id.as_str(), "agents" | "dispatcher" | "porque"))
        && !seen.iter().any(|id| id == "sessions")
    {
        return Err(ConfigError::InvalidPlugin);
    }
    *slot = seen;
    Ok(())
}

pub(crate) fn valid_model(value: &str) -> bool {
    value.len() <= MAX_MODEL_LEN
        && value
            .chars()
            .all(|ch| !ch.is_whitespace() && !ch.is_control())
}

pub(crate) fn lua_config_dir(
    explicit: Option<&str>,
    xdg: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(path) = nonempty(explicit) {
        return Some(PathBuf::from(path));
    }
    if let Some(xdg) = nonempty(xdg) {
        return Some(Path::new(xdg).join("harn"));
    }
    if let Some(home) = nonempty(home) {
        return Some(Path::new(home).join(".config").join("harn"));
    }
    None
}

const MAX_LUA_PACKAGES: usize = 8;
const MAX_LUA_PACKAGE_PATH: usize = 4096;

fn configured_lua_packages(
    file: Option<&str>,
    env: Option<&str>,
) -> Result<Vec<PathBuf>, ConfigError> {
    let raw = match nonempty(env) {
        Some(value) => split_lua_packages(value),
        None => lua_packages_in_file(file)?,
    };
    accept_lua_packages(&raw)
}

fn lua_packages_in_file(file: Option<&str>) -> Result<Vec<String>, ConfigError> {
    let Some(file) = file else {
        return Ok(Vec::new());
    };
    let parsed: FileConfig =
        toml::from_str(file).map_err(|err| ConfigError::Invalid(crate::fault::safe_error(&err)))?;
    Ok(parsed.lua_packages.unwrap_or_default())
}

fn split_lua_packages(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

fn accept_lua_packages(raw: &[String]) -> Result<Vec<PathBuf>, ConfigError> {
    if raw.len() > MAX_LUA_PACKAGES {
        return Err(ConfigError::Invalid("too many lua packages".to_string()));
    }
    let mut packages = Vec::with_capacity(raw.len());
    for item in raw {
        if item.len() > MAX_LUA_PACKAGE_PATH || item.contains('\0') {
            return Err(ConfigError::Invalid(
                "lua package path is invalid".to_string(),
            ));
        }
        let path = PathBuf::from(item);
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|_| ConfigError::Invalid("lua package is missing".to_string()))?;
        if meta.file_type().is_symlink() {
            return Err(ConfigError::Invalid("lua package is a symlink".to_string()));
        }
        if !meta.is_dir() {
            return Err(ConfigError::Invalid(
                "lua package is not a directory".to_string(),
            ));
        }
        let canonical = path
            .canonicalize()
            .map_err(|_| ConfigError::Invalid("lua package is missing".to_string()))?;
        if !canonical.is_dir() {
            return Err(ConfigError::Invalid(
                "lua package is not a directory".to_string(),
            ));
        }
        packages.push(canonical);
    }
    Ok(packages)
}

pub(crate) fn config_path(
    explicit: Option<&str>,
    xdg: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(path) = nonempty(explicit) {
        return Some(PathBuf::from(path));
    }
    if let Some(xdg) = nonempty(xdg) {
        return Some(Path::new(xdg).join("harn").join(FILE_NAME));
    }
    if let Some(home) = nonempty(home) {
        return Some(Path::new(home).join(".config").join("harn").join(FILE_NAME));
    }
    None
}

fn read_config_text(path: &Path, required: bool) -> Result<Option<String>, ConfigError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if required {
                return Err(ConfigError::Missing);
            }
            return Ok(None);
        }
        Err(err) => return Err(ConfigError::Read(crate::fault::safe_error(&err))),
    };
    if meta.file_type().is_symlink() {
        return Err(ConfigError::Invalid("config path is a symlink".to_string()));
    }
    if meta.len() > MAX_CONFIG_BYTES as u64 {
        return Err(ConfigError::TooLarge);
    }
    if !meta.is_file() {
        return Err(ConfigError::Invalid("not a file".to_string()));
    }
    let bytes = read_config_bytes(path)?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|err| ConfigError::Invalid(crate::fault::safe_error(&err)))
}

fn read_config_bytes(path: &Path) -> Result<Vec<u8>, ConfigError> {
    #[cfg(target_os = "linux")]
    {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(0x20000)
            .open(path)
            .map_err(|err| ConfigError::Read(crate::fault::safe_error(&err)))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|err| ConfigError::Read(crate::fault::safe_error(&err)))?;
        return Ok(bytes);
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::fs::read(path).map_err(|err| ConfigError::Read(crate::fault::safe_error(&err)))
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{
        Config, ConfigError, CoordinationMode, Layers, config_path, configured_lua_packages,
        from_layers,
    };

    fn layers<'a>(file: Option<&'a str>) -> Layers<'a> {
        Layers {
            file,
            listen_env: None,
            model_env: None,
            host: None,
            port: None,
            model: None,
            plugins_env: None,
            thinking_env: None,
            tool_rounds_env: None,
            tool_loop_rounds_env: None,
            host_bins_env: None,
            shell_host_env: None,
            coordination_env: None,
            max_parallel_env: None,
            task_retries_env: None,
            task_max_steps_env: None,
            task_max_tokens_env: None,
            task_timeout_env: None,
            run_max_steps_env: None,
            run_max_tokens_env: None,
            run_timeout_env: None,
            lua: None,
        }
    }

    #[test]
    fn missing_file_uses_defaults() {
        let config = match from_layers(layers(None)) {
            Ok(config) => config,
            Err(err) => panic!("defaults: {err}"),
        };
        assert_eq!(config, Config::default());
        let mut plugins = vec!["tools-core", "fetch", "plan", "skills", "sessions"];
        #[cfg(feature = "keel")]
        plugins.push("keel");
        plugins.extend(["user-input", "processes", "agents", "dispatcher", "lua"]);
        assert_eq!(config.plugins, plugins);
        assert_eq!(config.thinking, "none");
        assert_eq!(config.max_tool_rounds, 50);
        assert_eq!(config.tool_loop_rounds, 250);
        assert_eq!(config.url(), "http://127.0.0.1:4097");
        assert!(config.acp.delegate_client_capabilities);
    }

    #[test]
    fn lua_overlay_overrides_the_file_and_yields_to_the_environment() {
        let overlay = harn_lua::ConfigOverlay {
            model: Some("openai:from-lua".to_string()),
            shell_host: Some(true),
            ..harn_lua::ConfigOverlay::default()
        };
        let mut file_layers = layers(Some("model = \"openai:from-toml\"\nshell_host = false\n"));
        file_layers.lua = Some(&overlay);
        let config = match from_layers(file_layers) {
            Ok(config) => config,
            Err(error) => panic!("lua overlay: {error}"),
        };
        assert_eq!(config.model, "openai:from-lua");
        assert!(config.shell_host);
        let mut env_layers = layers(Some("model = \"openai:from-toml\"\n"));
        env_layers.lua = Some(&overlay);
        env_layers.model_env = Some("openai:from-env");
        let config = match from_layers(env_layers) {
            Ok(config) => config,
            Err(error) => panic!("env overlay: {error}"),
        };
        assert_eq!(config.model, "openai:from-env");
        let mut cli = layers(Some("model = \"openai:from-toml\"\n"));
        cli.lua = Some(&overlay);
        cli.model = Some("openai:from-cli");
        let config = match from_layers(cli) {
            Ok(config) => config,
            Err(error) => panic!("cli overlay: {error}"),
        };
        assert_eq!(config.model, "openai:from-cli");
    }

    #[test]
    fn lua_overlay_rejects_a_public_listen_address() {
        let overlay = harn_lua::ConfigOverlay {
            listen: Some("10.1.2.3:4097".to_string()),
            ..harn_lua::ConfigOverlay::default()
        };
        let mut layers = layers(None);
        layers.lua = Some(&overlay);
        match from_layers(layers) {
            Err(ConfigError::NotLoopback) => {}
            other => panic!("listen was {other:?}"),
        }
    }

    #[test]
    fn acp_delegation_stays_on_until_the_file_sets_it_off() {
        let explicit =
            match from_layers(layers(Some("[acp]\ndelegate_client_capabilities = true\n"))) {
                Ok(config) => config,
                Err(err) => panic!("acp file: {err}"),
            };
        assert!(explicit.acp.delegate_client_capabilities);
        let disabled = match from_layers(layers(Some(
            "[acp]\ndelegate_client_capabilities = false\n",
        ))) {
            Ok(config) => config,
            Err(err) => panic!("acp file: {err}"),
        };
        assert!(!disabled.acp.delegate_client_capabilities);
    }

    #[test]
    fn thinking_file_then_env() {
        let file_only = match from_layers(layers(Some("thinking = \"HIGH\"\n"))) {
            Ok(config) => config,
            Err(err) => panic!("thinking file: {err}"),
        };
        assert_eq!(file_only.thinking, "high");
        let mut with_env = layers(Some("thinking = \"HIGH\"\n"));
        with_env.thinking_env = Some("low");
        let config = match from_layers(with_env) {
            Ok(config) => config,
            Err(err) => panic!("thinking env: {err}"),
        };
        assert_eq!(config.thinking, "low");
    }

    #[test]
    fn tool_rounds_file_then_env() {
        let file_only = match from_layers(layers(Some("max_tool_rounds = 32\n"))) {
            Ok(config) => config,
            Err(err) => panic!("tool rounds file: {err}"),
        };
        assert_eq!(file_only.max_tool_rounds, 32);
        let mut with_env = layers(Some("max_tool_rounds = 32\n"));
        with_env.tool_rounds_env = Some("64");
        let config = match from_layers(with_env) {
            Ok(config) => config,
            Err(err) => panic!("tool rounds env: {err}"),
        };
        assert_eq!(config.max_tool_rounds, 64);
    }

    #[test]
    fn tool_rounds_outside_the_range_are_invalid() {
        let zero = match from_layers(layers(Some("max_tool_rounds = 0\n"))) {
            Ok(_) => panic!("zero tool rounds were accepted"),
            Err(err) => err,
        };
        assert_eq!(zero, ConfigError::InvalidToolRounds);
        let high = match from_layers(layers(Some("max_tool_rounds = 10001\n"))) {
            Ok(_) => panic!("high tool rounds were accepted"),
            Err(err) => err,
        };
        assert_eq!(high, ConfigError::InvalidToolRounds);
    }

    #[test]
    fn tool_rounds_at_the_limit_are_valid() {
        let config = match from_layers(layers(Some("max_tool_rounds = 10000\n"))) {
            Ok(config) => config,
            Err(err) => panic!("limit tool rounds: {err}"),
        };
        assert_eq!(config.max_tool_rounds, 10000);
    }

    #[test]
    fn tool_loop_rounds_file_then_env() {
        let file_only = match from_layers(layers(Some("tool_loop_rounds = 16\n"))) {
            Ok(config) => config,
            Err(err) => panic!("tool loop rounds file: {err}"),
        };
        assert_eq!(file_only.tool_loop_rounds, 16);
        let mut with_env = layers(Some("tool_loop_rounds = 16\n"));
        with_env.tool_loop_rounds_env = Some("32");
        let config = match from_layers(with_env) {
            Ok(config) => config,
            Err(err) => panic!("tool loop rounds env: {err}"),
        };
        assert_eq!(config.tool_loop_rounds, 32);
    }

    #[test]
    fn tool_loop_rounds_outside_the_range_are_invalid() {
        let zero = match from_layers(layers(Some("tool_loop_rounds = 0\n"))) {
            Ok(_) => panic!("zero tool loop rounds were accepted"),
            Err(err) => err,
        };
        assert_eq!(zero, ConfigError::InvalidToolLoopRounds);
        let high = match from_layers(layers(Some("tool_loop_rounds = 10001\n"))) {
            Ok(_) => panic!("high tool loop rounds were accepted"),
            Err(err) => err,
        };
        assert_eq!(high, ConfigError::InvalidToolLoopRounds);
    }

    #[test]
    fn unknown_thinking_level_is_invalid() {
        let err = match from_layers(layers(Some("thinking = \"maxed\"\n"))) {
            Ok(_) => panic!("unknown thinking level was accepted"),
            Err(err) => err,
        };
        assert_eq!(err, ConfigError::InvalidThinking);
    }

    #[test]
    fn empty_plugin_list_clears_the_default() {
        let config = match from_layers(layers(Some("plugins = []\n"))) {
            Ok(config) => config,
            Err(err) => panic!("empty plugins: {err}"),
        };
        assert!(config.plugins.is_empty());
    }

    #[test]
    fn host_bins_default_to_docker_and_reject_unknown_names() {
        let config = match from_layers(layers(None)) {
            Ok(config) => config,
            Err(err) => panic!("defaults: {err}"),
        };
        assert_eq!(config.host_bins, ["docker"]);
        let cleared = match from_layers(layers(Some("host_bins = []\n"))) {
            Ok(config) => config,
            Err(err) => panic!("empty host bins: {err}"),
        };
        assert!(cleared.host_bins.is_empty());
        let err = match from_layers(layers(Some("host_bins = [\"sh\"]\n"))) {
            Ok(_) => panic!("unknown host bin was accepted"),
            Err(err) => err,
        };
        assert_eq!(err, ConfigError::InvalidHostBin);
        let mut with_env = layers(Some("host_bins = []\n"));
        with_env.host_bins_env = Some("docker");
        let config = match from_layers(with_env) {
            Ok(config) => config,
            Err(err) => panic!("host bin env: {err}"),
        };
        assert_eq!(config.host_bins, ["docker"]);
    }

    #[test]
    fn shell_host_defaults_off_and_env_turns_it_on() {
        let config = match from_layers(layers(None)) {
            Ok(config) => config,
            Err(err) => panic!("defaults: {err}"),
        };
        assert!(!config.shell_host);
        let from_file = match from_layers(layers(Some("shell_host = true\n"))) {
            Ok(config) => config,
            Err(err) => panic!("file shell host: {err}"),
        };
        assert!(from_file.shell_host);
        let mut with_env = layers(Some("shell_host = false\n"));
        with_env.shell_host_env = Some("true");
        let from_env = match from_layers(with_env) {
            Ok(config) => config,
            Err(err) => panic!("env shell host: {err}"),
        };
        assert!(from_env.shell_host);
        let err = match from_layers({
            let mut layers = layers(None);
            layers.shell_host_env = Some("maybe");
            layers
        }) {
            Ok(_) => panic!("invalid shell host accepted"),
            Err(err) => err,
        };
        assert_eq!(err, ConfigError::InvalidShellHost);
    }

    #[test]
    fn plugin_settings_load_from_the_file_layer() {
        let config = match from_layers(layers(Some(
            "[plugin_settings.porque]\nconsolidation_enabled = true\ngraphiti_max_facts = 12\n",
        ))) {
            Ok(config) => config,
            Err(error) => panic!("plugin settings: {error}"),
        };
        let porque = match config.plugin_settings.get("porque") {
            Some(settings) => settings,
            None => panic!("porque settings are missing"),
        };
        assert_eq!(
            porque.get("consolidation_enabled"),
            Some(&crate::turns::PluginSettingValue::Boolean(true))
        );
        assert_eq!(
            porque.get("graphiti_max_facts"),
            Some(&crate::turns::PluginSettingValue::Integer(12))
        );
    }

    #[test]
    fn file_then_env_then_cli() {
        let mut layers = layers(Some(
            "listen = \"127.0.0.1:4100\"\nmodel = \"openai:from-file\"\n",
        ));
        layers.listen_env = Some("127.0.0.1:4200");
        layers.model_env = Some("openai:from-env");
        layers.port = Some(4300);
        layers.model = Some("openai:from-cli");
        let config = match from_layers(layers) {
            Ok(config) => config,
            Err(err) => panic!("layers: {err}"),
        };
        assert_eq!(config.listen.port(), 4300);
        assert_eq!(config.model, "openai:from-cli");
    }

    #[test]
    fn blank_env_does_not_clear_the_file() {
        let mut layers = layers(Some("model = \"openai:from-file\"\n"));
        layers.model_env = Some("   ");
        let config = match from_layers(layers) {
            Ok(config) => config,
            Err(err) => panic!("blank env: {err}"),
        };
        assert_eq!(config.model, "openai:from-file");
    }

    #[test]
    fn public_listen_is_rejected() {
        let err = match from_layers(layers(Some("listen = \"10.1.2.3:4097\"\n"))) {
            Ok(_) => panic!("public listen was accepted"),
            Err(err) => err,
        };
        assert_eq!(err, ConfigError::NotLoopback);
    }

    #[test]
    fn plugins_file_then_env() {
        let mut layers = layers(Some("plugins = [\"one\", \"two\"]\n"));
        layers.plugins_env = Some("two, one");
        let config = match from_layers(layers) {
            Ok(config) => config,
            Err(err) => panic!("plugins: {err}"),
        };
        assert_eq!(config.plugins, ["two", "one"]);
    }

    #[test]
    fn duplicate_plugin_is_invalid() {
        let err = match from_layers(layers(Some("plugins = [\"one\", \"one\"]\n"))) {
            Ok(_) => panic!("duplicate plugin was accepted"),
            Err(err) => err,
        };
        assert_eq!(err, ConfigError::InvalidPlugin);
    }

    #[test]
    fn session_dependent_plugins_require_sessions() {
        for plugin in ["agents", "dispatcher", "porque"] {
            let file = format!("plugins = [\"{plugin}\"]\n");
            let err = match from_layers(layers(Some(&file))) {
                Ok(_) => panic!("{plugin} without sessions was accepted"),
                Err(err) => err,
            };
            assert_eq!(err, ConfigError::InvalidPlugin);
        }

        let config = match from_layers(layers(Some("plugins = [\"sessions\", \"porque\"]\n"))) {
            Ok(config) => config,
            Err(err) => panic!("porque with sessions: {err}"),
        };
        assert_eq!(config.plugins, ["sessions", "porque"]);
    }

    #[test]
    fn skip_approvals_loads_without_rules() {
        let config = match from_layers(layers(Some("[capabilities]\nskip_approvals = true\n"))) {
            Ok(config) => config,
            Err(err) => panic!("skip approvals: {err}"),
        };
        assert!(config.capabilities.skip_approvals);
        assert!(config.capabilities.rules.is_empty());
        assert!(!Config::default().capabilities.skip_approvals);
    }

    #[test]
    fn coordination_defaults_to_single_and_env_wins() {
        let config = match from_layers(layers(None)) {
            Ok(config) => config,
            Err(err) => panic!("defaults: {err}"),
        };
        assert_eq!(config.coordination, CoordinationMode::Single);
        assert_eq!(config.swarm.max_parallel_agents, 3);
        assert_eq!(config.swarm.task_retries, 2);
        let file_only = match from_layers(layers(Some(
            "coordination = \"orchestrate\"\nmax_parallel_agents = 4\ntask_retries = 1\n",
        ))) {
            Ok(config) => config,
            Err(err) => panic!("file: {err}"),
        };
        assert_eq!(file_only.coordination, CoordinationMode::Orchestrate);
        assert_eq!(file_only.swarm.max_parallel_agents, 4);
        assert_eq!(file_only.swarm.task_retries, 1);
        let mut with_env = layers(Some("max_parallel_agents = 4\n"));
        with_env.max_parallel_env = Some("2");
        with_env.coordination_env = Some("orchestrate");
        let config = match from_layers(with_env) {
            Ok(config) => config,
            Err(err) => panic!("env: {err}"),
        };
        assert_eq!(config.coordination, CoordinationMode::Orchestrate);
        assert_eq!(config.swarm.max_parallel_agents, 2);
    }

    #[test]
    fn parallel_cap_rejects_zero_and_accepts_six() {
        let zero = match from_layers(layers(Some("max_parallel_agents = 0\n"))) {
            Ok(_) => panic!("zero was accepted"),
            Err(err) => err,
        };
        assert_eq!(zero, ConfigError::InvalidParallelAgents);
        let six = match from_layers(layers(Some("max_parallel_agents = 6\n"))) {
            Ok(config) => config,
            Err(err) => panic!("six was rejected: {err}"),
        };
        assert_eq!(six.swarm.max_parallel_agents, 6);
        let mode = match from_layers(layers(Some("coordination = \"both\"\n"))) {
            Ok(_) => panic!("unknown mode was accepted"),
            Err(err) => err,
        };
        assert_eq!(mode, ConfigError::InvalidCoordination);
    }

    #[test]
    fn unknown_key_is_invalid() {
        let err = match from_layers(layers(Some("token = \"secret\"\n"))) {
            Ok(_) => panic!("unknown key was accepted"),
            Err(err) => err,
        };
        match err {
            ConfigError::Invalid(detail) => {
                assert!(detail.contains("token"), "{detail}");
                assert!(!detail.contains("secret"), "{detail}");
            }
            other => panic!("expected invalid config, got {other}"),
        }
    }

    #[test]
    fn config_path_prefers_the_explicit_file() {
        let path = config_path(Some("/tmp/harn.toml"), Some("/xdg"), Some("/home/user"));
        assert_eq!(
            path.as_deref(),
            Some(std::path::Path::new("/tmp/harn.toml"))
        );
    }

    #[test]
    fn config_path_uses_xdg_then_home() {
        let xdg = config_path(None, Some("/xdg"), Some("/home/user"));
        assert_eq!(
            xdg.as_deref(),
            Some(std::path::Path::new("/xdg/harn/config.toml"))
        );
        let home = config_path(None, None, Some("/home/user"));
        assert_eq!(
            home.as_deref(),
            Some(std::path::Path::new("/home/user/.config/harn/config.toml"))
        );
        assert_eq!(config_path(None, Some("  "), Some("  ")), None);
    }

    #[test]
    fn lua_packages_come_from_the_file_and_a_symlink_is_rejected() {
        let root = std::env::temp_dir().join(format!(
            "harn-lua-packages-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).unwrap_or_else(|error| panic!("{error}"));
        let package = root.join("pkg");
        std::fs::create_dir(&package).unwrap_or_else(|error| panic!("{error}"));
        let text = format!("lua_packages = [\"{}\"]\n", package.display());
        let stored = match configured_lua_packages(Some(&text), None) {
            Ok(stored) => stored,
            Err(error) => panic!("{error}"),
        };
        let canonical = package
            .canonicalize()
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(stored, vec![canonical]);
        let link = root.join("link");
        std::os::unix::fs::symlink(&package, &link).unwrap_or_else(|error| panic!("{error}"));
        let linked = format!("lua_packages = [\"{}\"]\n", link.display());
        let err = match configured_lua_packages(Some(&linked), None) {
            Ok(_) => panic!("symlink package was accepted"),
            Err(error) => error,
        };
        match err {
            ConfigError::Invalid(detail) => assert!(detail.contains("symlink"), "{detail}"),
            other => panic!("expected invalid config, got {other}"),
        }
        let replaced = format!("{}", package.display());
        let from_env = match configured_lua_packages(Some(&linked), Some(&replaced)) {
            Ok(stored) => stored,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(from_env.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }
}
