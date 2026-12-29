use super::{
    Config, ConfigError, CoordinationMode, Layers, config_path, configured_lua_packages,
    from_layers,
};

mod path_tests;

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
    let explicit = match from_layers(layers(Some("[acp]\ndelegate_client_capabilities = true\n"))) {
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
