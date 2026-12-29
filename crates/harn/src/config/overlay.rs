use super::file_lua::{
    apply_file, apply_swarm_env, apply_tool_loop_rounds, configured_lua_packages, env_nonempty,
};
use super::plugin::{
    apply_cli, apply_coordination, apply_host_bin_list, apply_listen, apply_model, apply_parallel,
    apply_plugin_list, apply_shell_host, apply_thinking, apply_tool_rounds, plugin_setting,
    set_host_bins,
};
use super::*;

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

pub(super) fn from_layers(layers: Layers<'_>) -> Result<Config, ConfigError> {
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

pub(super) fn apply_overlay(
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
