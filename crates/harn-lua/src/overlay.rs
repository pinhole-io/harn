//! Values recorded by `harn.config`.

use std::collections::BTreeMap;

/// One non-sensitive plugin setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingValue {
    /// A boolean.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A short string.
    Text(String),
}

/// Partial settings from `harn.config`.
///
/// Absent fields do not replace the TOML layer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigOverlay {
    /// Loopback listen address.
    pub listen: Option<String>,
    /// Model ref.
    pub model: Option<String>,
    /// Plugin ids, in call order.
    pub plugins: Option<Vec<String>>,
    /// Thinking level.
    pub thinking: Option<String>,
    /// Model calls in one turn.
    pub max_tool_rounds: Option<u32>,
    /// Tool rounds in the chat ToolLoop lane.
    pub tool_loop_rounds: Option<u32>,
    /// Host program names. Harn accepts `docker` only.
    pub host_bins: Option<Vec<String>>,
    /// Run the shell tool as the server user.
    pub shell_host: Option<bool>,
    /// `single` or `orchestrate`.
    pub coordination: Option<String>,
    /// Plugin settings. Secrets are not accepted here.
    pub plugin_settings: BTreeMap<String, BTreeMap<String, SettingValue>>,
}

/// Config, permission rules, and whether any Lua file was present.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Overlay from `harn.config`. Empty when that call is absent.
    pub overlay: ConfigOverlay,
    /// Rules from `harn.permissions` in the user directory.
    pub permissions: crate::PermissionSpec,
    /// Rules from `harn.permissions` in opted-in packages.
    pub package_permissions: crate::PermissionSpec,
    /// Role, prompt, and check values from the user directory.
    pub policy: crate::PolicySpec,
    /// Role, prompt, and check values from opted-in packages.
    pub package_policy: crate::PolicySpec,
}
