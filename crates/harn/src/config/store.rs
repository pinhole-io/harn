//! Atomic persistence for the `config.toml` file layer.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    ConfigError, CoordinationMode, DEFAULT_MAX_PARALLEL_AGENTS, DEFAULT_MAX_TOOL_ROUNDS,
    DEFAULT_RUN_MAX_STEPS, DEFAULT_RUN_MAX_TOKENS, DEFAULT_RUN_TIMEOUT_SECS,
    DEFAULT_TASK_MAX_STEPS, DEFAULT_TASK_MAX_TOKENS, DEFAULT_TASK_RETRIES,
    DEFAULT_TASK_TIMEOUT_SECS, DEFAULT_TOOL_LOOP_ROUNDS, FileAcp, FileCapabilities, FileConfig,
    MAX_CONFIG_BYTES, SwarmLimitField, read_config_text, validate_swarm_limit,
};
use crate::turns::{PluginRegistry, PluginSettingValue, PluginSettings};

/// Synchronized owner of the mutable file layer.
pub(crate) struct ConfigFileStore {
    path: PathBuf,
    file: Mutex<FileConfig>,
}

impl ConfigFileStore {
    pub(crate) fn load(path: PathBuf) -> Result<Self, ConfigError> {
        let file = match read_config_text(&path, false)? {
            Some(text) => toml::from_str(&text)
                .map_err(|error| ConfigError::Invalid(crate::fault::safe_error(&error)))?,
            None => FileConfig::default(),
        };
        Ok(Self {
            path,
            file: Mutex::new(file),
        })
    }

    /// Saved plugin ids. `None` means the file does not set the list.
    pub(crate) fn plugin_ids(&self) -> Result<Option<Vec<String>>, ConfigError> {
        let file = self
            .file
            .lock()
            .map_err(|_| ConfigError::Write("config lock is unavailable".to_string()))?;
        Ok(file.plugins.clone())
    }

    /// Write the plugin list with `plugin_id` added or removed.
    ///
    /// A missing file list starts from `running_ids`. `environment_overrides`
    /// rejects the write because `HARN_PLUGINS` replaces the file at startup.
    pub(crate) fn set_plugin_enabled(
        &self,
        registry: &PluginRegistry,
        running_ids: &[String],
        plugin_id: &str,
        enabled: bool,
        environment_overrides: bool,
    ) -> Result<(), ConfigError> {
        if !crate::turns::valid_plugin_id(plugin_id) || !registry.ids().contains(&plugin_id) {
            return Err(ConfigError::InvalidPlugin);
        }
        if environment_overrides {
            return Err(ConfigError::PluginListFromEnvironment);
        }
        self.revise(|next| {
            let mut ids = next.plugins.clone().unwrap_or_else(|| running_ids.to_vec());
            if enabled {
                if !ids.iter().any(|id| id == plugin_id) {
                    ids.push(plugin_id.to_string());
                }
            } else {
                ids.retain(|id| id != plugin_id);
            }
            if needs_sessions(&ids) && !ids.iter().any(|id| id == "sessions") {
                return Err(ConfigError::PluginNeedsSessions);
            }
            let mut checked = Vec::new();
            super::set_plugins(&mut checked, &ids)?;
            next.plugins = Some(checked);
            Ok(())
        })
    }

    pub(crate) fn plugin_settings(&self) -> Result<PluginSettings, ConfigError> {
        let file = self
            .file
            .lock()
            .map_err(|_| ConfigError::Write("config lock is unavailable".to_string()))?;
        Ok(file.plugin_settings.clone().unwrap_or_default())
    }

    #[cfg(test)]
    pub(crate) fn skip_approvals(&self) -> Result<bool, ConfigError> {
        let file = self
            .file
            .lock()
            .map_err(|_| ConfigError::Write("config lock is unavailable".to_string()))?;
        Ok(file
            .capabilities
            .as_ref()
            .is_some_and(|capabilities| capabilities.skip_approvals))
    }

    #[cfg(test)]
    pub(crate) fn set_skip_approvals(&self, value: bool) -> Result<(), ConfigError> {
        self.update(|next| {
            let capabilities = next.capabilities.get_or_insert_with(|| FileCapabilities {
                rules: Vec::new(),
                skip_approvals: false,
            });
            capabilities.skip_approvals = value;
            if capabilities.rules.is_empty() && !capabilities.skip_approvals {
                next.capabilities = None;
            }
        })
    }

    #[cfg(test)]
    pub(crate) fn shell_host(&self) -> Result<bool, ConfigError> {
        let file = self
            .file
            .lock()
            .map_err(|_| ConfigError::Write("config lock is unavailable".to_string()))?;
        Ok(file.shell_host.unwrap_or(false))
    }

    #[cfg(test)]
    pub(crate) fn set_shell_host(&self, value: bool) -> Result<(), ConfigError> {
        self.update(|next| {
            next.shell_host = value.then_some(true);
        })
    }

    /// File values for the core settings menu. A missing swarm field uses its default.
    pub(crate) fn core_settings(&self) -> Result<CoreSettings, ConfigError> {
        let file = self
            .file
            .lock()
            .map_err(|_| ConfigError::Write("config lock is unavailable".to_string()))?;
        Ok(CoreSettings {
            skip_approvals: file
                .capabilities
                .as_ref()
                .is_some_and(|capabilities| capabilities.skip_approvals),
            shell_host: file.shell_host.unwrap_or(false),
            coordination: file
                .coordination
                .clone()
                .unwrap_or_else(|| CoordinationMode::Single.as_str().to_string()),
            max_parallel_agents: file_u32(file.max_parallel_agents, DEFAULT_MAX_PARALLEL_AGENTS),
            task_retries: file_u32(file.task_retries, DEFAULT_TASK_RETRIES),
            task_max_steps: file_u32(file.task_max_steps, DEFAULT_TASK_MAX_STEPS),
            task_max_tokens: file_u32(file.task_max_tokens, DEFAULT_TASK_MAX_TOKENS),
            task_timeout_secs: file.task_timeout_secs.unwrap_or(DEFAULT_TASK_TIMEOUT_SECS),
            run_max_steps: file_u32(file.run_max_steps, DEFAULT_RUN_MAX_STEPS),
            run_max_tokens: file_u32(file.run_max_tokens, DEFAULT_RUN_MAX_TOKENS),
            run_timeout_secs: file.run_timeout_secs.unwrap_or(DEFAULT_RUN_TIMEOUT_SECS),
            max_tool_rounds: file_u32(file.max_tool_rounds, DEFAULT_MAX_TOOL_ROUNDS),
            tool_loop_rounds: file_u32(file.tool_loop_rounds, DEFAULT_TOOL_LOOP_ROUNDS),
            delegate_client_capabilities: file
                .acp
                .as_ref()
                .and_then(|acp| acp.delegate_client_capabilities)
                .unwrap_or(true),
        })
    }

    /// Validate every supplied core field, then write the file once.
    pub(crate) fn save_core(&self, update: CoreFileUpdate) -> Result<(), ConfigError> {
        let coordination = match update.coordination.as_deref() {
            Some(value) => Some(
                CoordinationMode::parse(value)
                    .ok_or(ConfigError::InvalidCoordination)?
                    .as_str()
                    .to_string(),
            ),
            None => None,
        };
        let max_tool_rounds = match update.max_tool_rounds {
            Some(value) => {
                Some(super::valid_tool_rounds(value).ok_or(ConfigError::InvalidToolRounds)?)
            }
            None => None,
        };
        let tool_loop_rounds = match update.tool_loop_rounds {
            Some(value) => {
                Some(super::valid_tool_rounds(value).ok_or(ConfigError::InvalidToolLoopRounds)?)
            }
            None => None,
        };
        let mut swarm = Vec::with_capacity(update.swarm.len());
        for (field, value) in update.swarm {
            swarm.push((field, validate_swarm_limit(field, value)?));
        }
        self.update(|next| {
            if let Some(value) = update.skip_approvals {
                let capabilities = next.capabilities.get_or_insert_with(|| FileCapabilities {
                    rules: Vec::new(),
                    skip_approvals: false,
                });
                capabilities.skip_approvals = value;
                if capabilities.rules.is_empty() && !capabilities.skip_approvals {
                    next.capabilities = None;
                }
            }
            if let Some(value) = update.shell_host {
                next.shell_host = value.then_some(true);
            }
            if let Some(value) = coordination {
                next.coordination = Some(value);
            }
            for (field, value) in swarm {
                match field {
                    SwarmLimitField::MaxParallel => next.max_parallel_agents = Some(value),
                    SwarmLimitField::TaskRetries => next.task_retries = Some(value),
                    SwarmLimitField::TaskMaxSteps => next.task_max_steps = Some(value),
                    SwarmLimitField::TaskMaxTokens => next.task_max_tokens = Some(value),
                    SwarmLimitField::TaskTimeout => next.task_timeout_secs = Some(value),
                    SwarmLimitField::RunMaxSteps => next.run_max_steps = Some(value),
                    SwarmLimitField::RunMaxTokens => next.run_max_tokens = Some(value),
                    SwarmLimitField::RunTimeout => next.run_timeout_secs = Some(value),
                }
            }
            if let Some(value) = max_tool_rounds {
                next.max_tool_rounds = Some(u64::from(value));
            }
            if let Some(value) = tool_loop_rounds {
                next.tool_loop_rounds = Some(u64::from(value));
            }
            if let Some(value) = update.delegate_client_capabilities {
                next.acp = (!value).then_some(FileAcp {
                    delegate_client_capabilities: Some(false),
                });
            }
        })
    }

    pub(crate) fn set_plugin_setting(
        &self,
        registry: &PluginRegistry,
        plugin_id: &str,
        key: &str,
        value: PluginSettingValue,
    ) -> Result<(), ConfigError> {
        registry
            .validate_setting(plugin_id, key, &value)
            .map_err(|error| ConfigError::Invalid(error.message.to_string()))?;
        self.update(|next| {
            next.plugin_settings
                .get_or_insert_with(PluginSettings::new)
                .entry(plugin_id.to_string())
                .or_default()
                .insert(key.to_string(), value);
        })
    }

    fn update(&self, change: impl FnOnce(&mut FileConfig)) -> Result<(), ConfigError> {
        self.revise(|next| {
            change(next);
            Ok(())
        })
    }

    fn revise(
        &self,
        change: impl FnOnce(&mut FileConfig) -> Result<(), ConfigError>,
    ) -> Result<(), ConfigError> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| ConfigError::Write("config lock is unavailable".to_string()))?;
        if let Some(text) = super::read_config_text(&self.path, false)? {
            let disk = toml::from_str(&text)
                .map_err(|error| ConfigError::Invalid(crate::fault::safe_error(&error)))?;
            *file = disk;
        }
        let mut next = file.clone();
        change(&mut next)?;
        let text = toml::to_string_pretty(&next)
            .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))?;
        if text.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge);
        }
        write_atomic(&self.path, text.as_bytes())?;
        *file = next;
        Ok(())
    }
}

/// One validated core-settings write.
pub(crate) struct CoreFileUpdate {
    pub(crate) skip_approvals: Option<bool>,
    pub(crate) shell_host: Option<bool>,
    pub(crate) coordination: Option<String>,
    pub(crate) swarm: Vec<(SwarmLimitField, u64)>,
    pub(crate) max_tool_rounds: Option<u64>,
    pub(crate) tool_loop_rounds: Option<u64>,
    pub(crate) delegate_client_capabilities: Option<bool>,
}

fn needs_sessions(ids: &[String]) -> bool {
    ids.iter()
        .any(|id| matches!(id.as_str(), "agents" | "dispatcher" | "porque"))
}

/// Core menu values read from the file layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CoreSettings {
    pub(crate) skip_approvals: bool,
    pub(crate) shell_host: bool,
    pub(crate) coordination: String,
    pub(crate) max_parallel_agents: u32,
    pub(crate) task_retries: u32,
    pub(crate) task_max_steps: u32,
    pub(crate) task_max_tokens: u32,
    pub(crate) task_timeout_secs: u64,
    pub(crate) run_max_steps: u32,
    pub(crate) run_max_tokens: u32,
    pub(crate) run_timeout_secs: u64,
    pub(crate) max_tool_rounds: u32,
    pub(crate) tool_loop_rounds: u32,
    pub(crate) delegate_client_capabilities: bool,
}

impl Default for CoreSettings {
    fn default() -> Self {
        Self {
            skip_approvals: false,
            shell_host: false,
            coordination: CoordinationMode::Single.as_str().to_string(),
            max_parallel_agents: DEFAULT_MAX_PARALLEL_AGENTS,
            task_retries: DEFAULT_TASK_RETRIES,
            task_max_steps: DEFAULT_TASK_MAX_STEPS,
            task_max_tokens: DEFAULT_TASK_MAX_TOKENS,
            task_timeout_secs: DEFAULT_TASK_TIMEOUT_SECS,
            run_max_steps: DEFAULT_RUN_MAX_STEPS,
            run_max_tokens: DEFAULT_RUN_MAX_TOKENS,
            run_timeout_secs: DEFAULT_RUN_TIMEOUT_SECS,
            max_tool_rounds: DEFAULT_MAX_TOOL_ROUNDS,
            tool_loop_rounds: DEFAULT_TOOL_LOOP_ROUNDS,
            delegate_client_capabilities: true,
        }
    }
}

fn file_u32(value: Option<u64>, default: u32) -> u32 {
    value
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(default)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    let parent = path
        .parent()
        .ok_or_else(|| ConfigError::Write("config path has no parent".to_string()))?;
    let parent_existed = parent.exists();
    std::fs::create_dir_all(parent)
        .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))?;
    if !parent_existed {
        set_directory_permissions(parent)?;
    }

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);
    let suffix = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let temporary = parent.join(format!(".{file_name}.tmp-{}-{suffix}", std::process::id()));

    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        set_file_mode(&mut options);
        let mut output = options
            .open(&temporary)
            .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))?;
        output
            .write_all(bytes)
            .and_then(|()| output.sync_all())
            .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))
                .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))?;
        }
        std::fs::rename(&temporary, path)
            .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(unix)]
fn set_file_mode(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
}

#[cfg(not(unix))]
fn set_file_mode(_options: &mut OpenOptions) {}

#[cfg(unix)]
fn set_directory_permissions(path: &Path) -> Result<(), ConfigError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))
}

#[cfg(not(unix))]
fn set_directory_permissions(_path: &Path) -> Result<(), ConfigError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::ConfigFileStore;
    use crate::turns::{
        PluginRegistry, PluginSettingDefault, PluginSettingKind, PluginSettingSpec,
        PluginSettingValue, PluginSpec, TurnPlugin,
    };

    const SETTINGS: &[PluginSettingSpec] = &[PluginSettingSpec {
        key: "enabled",
        label: "Enabled",
        description: "Test setting.",
        kind: PluginSettingKind::Boolean,
        default: PluginSettingDefault::Boolean(false),
        environment: &[],
    }];

    struct Configurable;

    impl TurnPlugin for Configurable {
        fn spec(&self) -> PluginSpec {
            PluginSpec::named("configurable").with_settings(SETTINGS)
        }
    }

    #[test]
    fn update_preserves_existing_fields_and_uses_private_mode() {
        let directory = std::env::temp_dir().join(format!(
            "harn-config-store-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        if let Err(error) = std::fs::create_dir_all(&directory) {
            panic!("create temp config directory: {error}");
        }
        let path = directory.join("config.toml");
        if let Err(error) = std::fs::write(&path, "model = \"openai:test\"\n") {
            panic!("write initial config: {error}");
        }
        let store = match ConfigFileStore::load(path.clone()) {
            Ok(store) => store,
            Err(error) => panic!("load config store: {error}"),
        };
        let mut registry = PluginRegistry::new();
        if let Err(error) = registry.register(Arc::new(Configurable)) {
            panic!("register plugin: {}", error.message);
        }

        if let Err(error) = store.set_plugin_setting(
            &registry,
            "configurable",
            "enabled",
            PluginSettingValue::Boolean(true),
        ) {
            panic!("persist plugin setting: {error}");
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => panic!("read config: {error}"),
        };
        assert!(text.contains("model = \"openai:test\""));
        assert!(text.contains("[plugin_settings.configurable]"));
        assert!(text.contains("enabled = true"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = match std::fs::metadata(&path) {
                Ok(metadata) => metadata.permissions().mode() & 0o777,
                Err(error) => panic!("config metadata: {error}"),
            };
            assert_eq!(mode, 0o600);
        }
        if let Err(error) = std::fs::remove_dir_all(directory) {
            panic!("remove temp config directory: {error}");
        }
    }

    #[test]
    fn shell_host_round_trips() {
        let directory = std::env::temp_dir().join(format!(
            "harn-config-shell-host-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        if let Err(error) = std::fs::create_dir_all(&directory) {
            panic!("create temp config directory: {error}");
        }
        let path = directory.join("config.toml");
        let store = match ConfigFileStore::load(path.clone()) {
            Ok(store) => store,
            Err(error) => panic!("load config store: {error}"),
        };
        assert_eq!(store.shell_host(), Ok(false));
        if let Err(error) = store.set_shell_host(true) {
            panic!("enable shell host: {error}");
        }
        assert_eq!(store.shell_host(), Ok(true));
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => panic!("read config: {error}"),
        };
        assert!(text.contains("shell_host = true"));
        if let Err(error) = store.set_shell_host(false) {
            panic!("disable shell host: {error}");
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => panic!("read config: {error}"),
        };
        assert!(!text.contains("shell_host"));
        if let Err(error) = std::fs::remove_dir_all(directory) {
            panic!("remove temp config directory: {error}");
        }
    }

    #[test]
    fn acp_opt_out_survives_a_core_setting_write() {
        let directory = std::env::temp_dir().join(format!(
            "harn-config-acp-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        if let Err(error) = std::fs::create_dir_all(&directory) {
            panic!("create temp config directory: {error}");
        }
        let path = directory.join("config.toml");
        if let Err(error) = std::fs::write(&path, "[acp]\ndelegate_client_capabilities = false\n") {
            panic!("write config: {error}");
        }
        let store = match ConfigFileStore::load(path.clone()) {
            Ok(store) => store,
            Err(error) => panic!("load config store: {error}"),
        };
        if let Err(error) = store.set_shell_host(true) {
            panic!("enable shell host: {error}");
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => panic!("read config: {error}"),
        };
        assert!(text.contains("delegate_client_capabilities = false"));
        if let Err(error) = std::fs::remove_dir_all(directory) {
            panic!("remove temp config directory: {error}");
        }
    }

    #[test]
    fn skip_approvals_round_trips_and_keeps_rules() {
        let directory = std::env::temp_dir().join(format!(
            "harn-config-skip-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        if let Err(error) = std::fs::create_dir_all(&directory) {
            panic!("create temp config directory: {error}");
        }
        let path = directory.join("config.toml");
        let initial =
            "[[capabilities.rules]]\ntool = \"write\"\nresource = \"*\"\ndecision = \"deny\"\n";
        if let Err(error) = std::fs::write(&path, initial) {
            panic!("write initial config: {error}");
        }
        let store = match ConfigFileStore::load(path.clone()) {
            Ok(store) => store,
            Err(error) => panic!("load config store: {error}"),
        };
        assert_eq!(store.skip_approvals(), Ok(false));

        if let Err(error) = store.set_skip_approvals(true) {
            panic!("enable skip approvals: {error}");
        }
        assert_eq!(store.skip_approvals(), Ok(true));
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => panic!("read config: {error}"),
        };
        let reloaded = match crate::config::from_layers(crate::config::Layers {
            file: Some(&text),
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
        }) {
            Ok(config) => config,
            Err(error) => panic!("reload config: {error}"),
        };
        assert!(reloaded.capabilities.skip_approvals);
        assert_eq!(reloaded.capabilities.rules.len(), 1);

        if let Err(error) = store.set_skip_approvals(false) {
            panic!("disable skip approvals: {error}");
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => panic!("read config: {error}"),
        };
        assert!(!text.contains("skip_approvals"));
        assert!(text.contains("decision = \"deny\""));
        if let Err(error) = std::fs::remove_dir_all(directory) {
            panic!("remove temp config directory: {error}");
        }
    }

    struct NamedPlugin(&'static str);

    impl TurnPlugin for NamedPlugin {
        fn spec(&self) -> PluginSpec {
            PluginSpec::named(self.0)
        }
    }

    #[test]
    fn plugin_enable_writes_the_list_and_keeps_sessions() {
        let directory = std::env::temp_dir().join(format!(
            "harn-plugin-enable-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        if let Err(error) = std::fs::create_dir_all(&directory) {
            panic!("create temp config directory: {error}");
        }
        let path = directory.join("config.toml");
        let store = match ConfigFileStore::load(path.clone()) {
            Ok(store) => store,
            Err(error) => panic!("load config store: {error}"),
        };
        let mut registry = PluginRegistry::new();
        for id in ["skills", "sessions", "agents"] {
            if let Err(error) = registry.register(Arc::new(NamedPlugin(id))) {
                panic!("register {id}: {}", error.message);
            }
        }
        let registry = registry;
        let running = Vec::new();

        if let Err(error) = store.set_plugin_enabled(&registry, &running, "skills", true, false) {
            panic!("enable skills: {error}");
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => panic!("read config: {error}"),
        };
        assert!(text.contains("plugins = [\"skills\"]") || text.contains("\"skills\""));

        let blocked = store.set_plugin_enabled(&registry, &running, "agents", true, false);
        assert_eq!(blocked, Err(crate::ConfigError::PluginNeedsSessions));

        if let Err(error) = store.set_plugin_enabled(&registry, &running, "sessions", true, false) {
            panic!("enable sessions: {error}");
        }
        if let Err(error) = store.set_plugin_enabled(&registry, &running, "agents", true, false) {
            panic!("enable agents: {error}");
        }
        let kept = store.set_plugin_enabled(&registry, &running, "sessions", false, false);
        assert_eq!(kept, Err(crate::ConfigError::PluginNeedsSessions));
        let locked = store.set_plugin_enabled(&registry, &running, "skills", false, true);
        assert_eq!(locked, Err(crate::ConfigError::PluginListFromEnvironment));
        let unknown = store.set_plugin_enabled(&registry, &running, "missing", true, false);
        assert_eq!(unknown, Err(crate::ConfigError::InvalidPlugin));

        let ids = match store.plugin_ids() {
            Ok(ids) => ids,
            Err(error) => panic!("read plugin ids: {error}"),
        };
        assert_eq!(
            ids,
            Some(vec![
                "skills".to_string(),
                "sessions".to_string(),
                "agents".to_string()
            ])
        );
        if let Err(error) = std::fs::remove_dir_all(directory) {
            panic!("remove temp config directory: {error}");
        }
    }

    fn unique_suffix() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    }
}
