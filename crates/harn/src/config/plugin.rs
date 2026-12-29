use super::*;

pub(super) fn plugin_setting(value: &harn_lua::SettingValue) -> crate::turns::PluginSettingValue {
    match value {
        harn_lua::SettingValue::Bool(value) => crate::turns::PluginSettingValue::Boolean(*value),
        harn_lua::SettingValue::Int(value) => crate::turns::PluginSettingValue::Integer(*value),
        harn_lua::SettingValue::Text(value) => {
            crate::turns::PluginSettingValue::Text(value.clone())
        }
    }
}

pub(super) fn parse_capabilities(value: FileCapabilities) -> Result<CapabilityConfig, ConfigError> {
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

pub(super) fn apply_cli(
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

pub(super) fn apply_listen(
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

pub(super) fn apply_model(
    slot: &mut String,
    value: &str,
    empty_means_unset: bool,
) -> Result<(), ConfigError> {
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

pub(super) fn apply_thinking(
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

pub(super) fn apply_tool_rounds(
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

pub(super) fn apply_coordination(
    slot: &mut CoordinationMode,
    value: &str,
) -> Result<(), ConfigError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    *slot = CoordinationMode::parse(value).ok_or(ConfigError::InvalidCoordination)?;
    Ok(())
}

pub(super) fn apply_parallel(slot: &mut u32, value: &str) -> Result<(), ConfigError> {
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

pub(super) fn valid_parallel(value: u64) -> Option<u32> {
    let width = u32::try_from(value).ok()?;
    (width >= 1).then_some(width)
}

pub(super) fn apply_plugin_list(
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

pub(super) fn apply_shell_host(slot: &mut bool, value: &str) -> Result<(), ConfigError> {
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

pub(super) fn apply_host_bin_list(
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

pub(super) fn set_host_bins(slot: &mut Vec<String>, names: &[&str]) -> Result<(), ConfigError> {
    let bins = harn_sandbox::HostBins::parse(names.iter().copied())
        .map_err(|_| ConfigError::InvalidHostBin)?;
    *slot = bins.names().to_vec();
    Ok(())
}

pub(super) fn set_plugins(slot: &mut Vec<String>, ids: &[String]) -> Result<(), ConfigError> {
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
