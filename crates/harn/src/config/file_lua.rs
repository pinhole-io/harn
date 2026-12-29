use super::plugin::{
    apply_coordination, apply_listen, apply_model, apply_thinking, parse_capabilities,
    set_host_bins,
};
use super::*;

pub(super) fn apply_file(config: &mut Config, text: &str) -> Result<(), ConfigError> {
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

pub(super) fn apply_swarm_file(
    limits: &mut SwarmLimits,
    file: &FileConfig,
) -> Result<(), ConfigError> {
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

pub(super) fn apply_swarm_env(
    limits: &mut SwarmLimits,
    layers: &Layers<'_>,
) -> Result<(), ConfigError> {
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

pub(super) fn apply_ranged_u32(
    slot: &mut u32,
    value: &str,
    min: u32,
    max: u32,
) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    let parsed: u64 = value.parse().map_err(|_| ConfigError::InvalidSwarmLimit)?;
    *slot = ranged_u32(parsed, min, max)?;
    Ok(())
}

pub(super) fn apply_ranged_u64(
    slot: &mut u64,
    value: &str,
    min: u64,
    max: u64,
) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    let parsed: u64 = value.parse().map_err(|_| ConfigError::InvalidSwarmLimit)?;
    *slot = ranged_u64(parsed, min, max)?;
    Ok(())
}

pub(super) fn ranged_u32(value: u64, min: u32, max: u32) -> Result<u32, ConfigError> {
    let value = u32::try_from(value).map_err(|_| ConfigError::InvalidSwarmLimit)?;
    if value < min || value > max {
        return Err(ConfigError::InvalidSwarmLimit);
    }
    Ok(value)
}

pub(super) fn ranged_u64(value: u64, min: u64, max: u64) -> Result<u64, ConfigError> {
    if value < min || value > max {
        return Err(ConfigError::InvalidSwarmLimit);
    }
    Ok(value)
}

pub(super) fn apply_tool_loop_rounds(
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

pub(super) fn valid_tool_rounds(value: u64) -> Option<u32> {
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

pub(super) const MAX_LUA_PACKAGES: usize = 8;

pub(super) const MAX_LUA_PACKAGE_PATH: usize = 4096;

pub(super) fn configured_lua_packages(
    file: Option<&str>,
    env: Option<&str>,
) -> Result<Vec<PathBuf>, ConfigError> {
    let raw = match nonempty(env) {
        Some(value) => split_lua_packages(value),
        None => lua_packages_in_file(file)?,
    };
    accept_lua_packages(&raw)
}

pub(super) fn lua_packages_in_file(file: Option<&str>) -> Result<Vec<String>, ConfigError> {
    let Some(file) = file else {
        return Ok(Vec::new());
    };
    let parsed: FileConfig =
        toml::from_str(file).map_err(|err| ConfigError::Invalid(crate::fault::safe_error(&err)))?;
    Ok(parsed.lua_packages.unwrap_or_default())
}

pub(super) fn split_lua_packages(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

pub(super) fn accept_lua_packages(raw: &[String]) -> Result<Vec<PathBuf>, ConfigError> {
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

pub(super) fn read_config_text(path: &Path, required: bool) -> Result<Option<String>, ConfigError> {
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

pub(super) fn read_config_bytes(path: &Path) -> Result<Vec<u8>, ConfigError> {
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
        Ok(bytes)
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::fs::read(path).map_err(|err| ConfigError::Read(crate::fault::safe_error(&err)))
    }
}

pub(super) fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(super) fn nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}
