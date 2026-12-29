use std::sync::Arc;

use super::ConfigFileStore;
use crate::turns::{
    PluginRegistry, PluginSettingDefault, PluginSettingKind, PluginSettingSpec, PluginSettingValue,
    PluginSpec, TurnPlugin,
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
