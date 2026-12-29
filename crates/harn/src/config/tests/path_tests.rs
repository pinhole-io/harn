use super::*;

#[test]
fn coordination_defaults_to_single_and_env_wins() {
    let config = match from_layers(layers(None)) {
        Ok(config) => config,
        Err(err) => panic!("defaults: {err}"),
    };
    assert_eq!(config.coordination, CoordinationMode::Single);
    assert_eq!(config.swarm.max_parallel_agents, 3);
    assert_eq!(config.swarm.task_retries, 8);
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
    std::fs::create_dir_all(&root).unwrap_or_else(|error| panic!("{error:?}"));
    let package = root.join("pkg");
    std::fs::create_dir(&package).unwrap_or_else(|error| panic!("{error:?}"));
    let text = format!("lua_packages = [\"{}\"]\n", package.display());
    let stored = match configured_lua_packages(Some(&text), None) {
        Ok(stored) => stored,
        Err(error) => panic!("{error:?}"),
    };
    let canonical = package
        .canonicalize()
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(stored, vec![canonical]);
    let link = root.join("link");
    std::os::unix::fs::symlink(&package, &link).unwrap_or_else(|error| panic!("{error:?}"));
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
        Err(error) => panic!("{error:?}"),
    };
    assert_eq!(from_env.len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}
