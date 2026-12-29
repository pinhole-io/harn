#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) listen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) plugins: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) thinking: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_tool_rounds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_loop_rounds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) host_bins: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) shell_host: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) coordination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_parallel_agents: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) task_retries: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) task_max_steps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) task_max_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) task_timeout_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) run_max_steps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) run_max_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) run_timeout_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) capabilities: Option<FileCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) plugin_settings: Option<crate::turns::PluginSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) acp: Option<FileAcp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) lua_packages: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileAcp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) delegate_client_capabilities: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileCapabilities {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) rules: Vec<FileCapabilityRule>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) skip_approvals: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileCapabilityRule {
    pub(super) tool: String,
    pub(super) resource: String,
    pub(super) decision: String,
}

pub(super) struct Layers<'a> {
    pub(super) file: Option<&'a str>,
    pub(super) listen_env: Option<&'a str>,
    pub(super) model_env: Option<&'a str>,
    pub(super) host: Option<&'a str>,
    pub(super) port: Option<u16>,
    pub(super) model: Option<&'a str>,
    pub(super) plugins_env: Option<&'a str>,
    pub(super) thinking_env: Option<&'a str>,
    pub(super) tool_rounds_env: Option<&'a str>,
    pub(super) tool_loop_rounds_env: Option<&'a str>,
    pub(super) host_bins_env: Option<&'a str>,
    pub(super) shell_host_env: Option<&'a str>,
    pub(super) coordination_env: Option<&'a str>,
    pub(super) max_parallel_env: Option<&'a str>,
    pub(super) task_retries_env: Option<&'a str>,
    pub(super) task_max_steps_env: Option<&'a str>,
    pub(super) task_max_tokens_env: Option<&'a str>,
    pub(super) task_timeout_env: Option<&'a str>,
    pub(super) run_max_steps_env: Option<&'a str>,
    pub(super) run_max_tokens_env: Option<&'a str>,
    pub(super) run_timeout_env: Option<&'a str>,
    pub(super) lua: Option<&'a harn_lua::ConfigOverlay>,
}
