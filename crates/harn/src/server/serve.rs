use std::net::SocketAddr;
use std::sync::Arc;

use std::time::Duration;

use tokio::net::TcpListener;

use super::state::{ModelBoot, boot_with_model};

/// Failure while starting or running the server.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The caller asked for a non-loopback address.
    #[error("bind address is not loopback")]
    NotLoopback,
    /// The socket could not be bound.
    #[error("failed to bind {addr}: {source}")]
    Bind {
        /// Address that failed.
        addr: SocketAddr,
        /// OS error from the bind.
        #[source]
        source: std::io::Error,
    },
    /// The initial ready event could not be encoded.
    #[error("failed to record ready event")]
    Ready,
    /// The model HTTP client could not be built.
    #[error("failed to build model client: {0}")]
    Model(String),
    /// The config named a plugin the catalog cannot enable.
    #[error("plugin list is invalid: {0}")]
    Plugins(String),
    /// The persistent config layer could not be opened.
    #[error("config is unavailable: {0}")]
    Config(String),
    /// An enabled plugin could not initialize its backend.
    #[error("failed to start plugin {plugin}: {reason}")]
    PluginStart {
        /// Stable plugin id.
        plugin: &'static str,
        /// Safe reason that does not expose backend credentials.
        reason: String,
    },
    /// The accept loop stopped.
    #[error("server stopped: {source}")]
    Serve {
        /// OS error from the accept loop.
        #[source]
        source: std::io::Error,
    },
}

/// Bind `addr` and serve until Ctrl-C.
///
/// `addr` must be a loopback address. A non-loopback address returns
/// [`ServeError::NotLoopback`] and does not open a socket. `model` is the
/// model ref from [`crate::Config`]. `plugin_ids` are enabled in that order.
/// `thinking` is the `reasoning_effort` value from config.
/// `max_tool_rounds` is the tool-round limit from config.
/// `tool_loop_rounds` is the chat ToolLoop lane budget from config.
pub async fn serve(
    addr: SocketAddr,
    model: &str,
    plugin_ids: &[String],
    thinking: &str,
    max_tool_rounds: u32,
    tool_loop_rounds: u32,
    capabilities: &crate::config::CapabilityConfig,
) -> Result<(), ServeError> {
    let plugin_settings = crate::turns::PluginSettings::new();
    serve_inner(ServeConfig {
        addr,
        model,
        plugin_ids,
        thinking,
        max_tool_rounds,
        tool_loop_rounds,
        coordination: crate::config::CoordinationMode::Single,
        swarm: crate::config::SwarmLimits::default(),
        capabilities,
        plugin_settings: &plugin_settings,
        config_store: None,
        host_bins: harn_sandbox::HostBins::docker(),
        shell_host: false,
        delegate_client: false,
        lua_dir: None,
        lua_packages: Vec::new(),
        lua_permissions: &harn_lua::PermissionSpec::default(),
        lua_package_permissions: &harn_lua::PermissionSpec::default(),
        lua_policy: &harn_lua::PolicySpec::default(),
        lease: None,
    })
    .await
}

/// Serve with the complete loaded configuration and a writable file layer.
pub async fn serve_config(config: &crate::Config) -> Result<(), ServeError> {
    serve_with_lease(config, None).await
}

/// Serve like [`serve_config`] and stop when the last `harn acp` client exits.
pub async fn serve_leased_config(config: &crate::Config) -> Result<(), ServeError> {
    let lease = super::lease::lease_path(config.listen.port());
    serve_with_lease(config, Some(lease)).await
}

async fn serve_with_lease(
    config: &crate::Config,
    lease: Option<std::path::PathBuf>,
) -> Result<(), ServeError> {
    let store = match config.file_store() {
        Ok(store) => Some(Arc::new(store)),
        Err(crate::ConfigError::PathUnavailable) => None,
        Err(error) => {
            return Err(ServeError::Config(crate::fault::safe_error(&error)));
        }
    };
    let host_bins = harn_sandbox::HostBins::parse(config.host_bins.iter().map(String::as_str))
        .map_err(|_| ServeError::Config("invalid host bin".to_string()))?;
    serve_inner(ServeConfig {
        addr: config.listen,
        model: &config.model,
        plugin_ids: &config.plugins,
        thinking: &config.thinking,
        max_tool_rounds: config.max_tool_rounds,
        tool_loop_rounds: config.tool_loop_rounds,
        coordination: config.coordination,
        swarm: config.swarm,
        capabilities: &config.capabilities,
        plugin_settings: &config.plugin_settings,
        config_store: store,
        host_bins,
        shell_host: config.shell_host,
        delegate_client: config.acp.delegate_client_capabilities,
        lua_dir: config.lua_dir.clone(),
        lua_packages: config.lua_packages.clone(),
        lua_permissions: &config.lua_permissions,
        lua_package_permissions: &config.lua_package_permissions,
        lua_policy: &config.lua_policy,
        lease,
    })
    .await
}

struct ServeConfig<'a> {
    addr: SocketAddr,
    model: &'a str,
    plugin_ids: &'a [String],
    thinking: &'a str,
    max_tool_rounds: u32,
    tool_loop_rounds: u32,
    coordination: crate::config::CoordinationMode,
    swarm: crate::config::SwarmLimits,
    capabilities: &'a crate::config::CapabilityConfig,
    plugin_settings: &'a crate::turns::PluginSettings,
    config_store: Option<Arc<crate::config::ConfigFileStore>>,
    host_bins: harn_sandbox::HostBins,
    shell_host: bool,
    delegate_client: bool,
    lua_dir: Option<std::path::PathBuf>,
    lua_packages: Vec<std::path::PathBuf>,
    lua_permissions: &'a harn_lua::PermissionSpec,
    lua_package_permissions: &'a harn_lua::PermissionSpec,
    lua_policy: &'a harn_lua::PolicySpec,
    lease: Option<std::path::PathBuf>,
}

async fn serve_inner(config: ServeConfig<'_>) -> Result<(), ServeError> {
    let ServeConfig {
        addr,
        model,
        plugin_ids,
        thinking,
        max_tool_rounds,
        tool_loop_rounds,
        coordination,
        swarm,
        capabilities,
        plugin_settings,
        config_store,
        host_bins,
        shell_host,
        delegate_client,
        lua_dir,
        lua_packages,
        lua_permissions,
        lua_package_permissions,
        lua_policy,
        lease,
    } = config;
    if !addr.ip().is_loopback() {
        tracing::warn!("refused non-loopback bind");
        return Err(ServeError::NotLoopback);
    }
    let state = boot_with_model(ModelBoot {
        model,
        plugin_ids,
        thinking,
        max_tool_rounds,
        tool_loop_rounds,
        coordination,
        swarm,
        capabilities,
        plugin_settings,
        config_store,
        host_bins,
        shell_host,
        delegate_client,
        lua_dir,
        lua_packages,
        lua_permissions: lua_permissions.clone(),
        lua_package_permissions: lua_package_permissions.clone(),
        lua_policy: lua_policy.clone(),
    })
    .await?;
    if let Err(error) = state.token.persist() {
        state.shutdown_resources().await;
        return Err(error);
    }
    let cleanup = state.clone();
    let shutdown = state.shutdown.clone();
    let windows = state.context_windows.clone();
    tokio::spawn(async move {
        match super::catalog::fetch_model_catalog().await {
            Ok(catalog) => {
                let count = catalog.details.len();
                windows.replace(catalog.windows());
                tracing::info!(windows = count, "model context windows loaded");
            }
            Err(err) => {
                tracing::warn!(error = %err, "model context windows not loaded");
            }
        }
    });
    let app = super::routes::router(state);
    let listener = match TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(source) => {
            tracing::warn!("failed to bind");
            cleanup.shutdown_resources().await;
            return Err(ServeError::Bind { addr, source });
        }
    };
    let bound = match listener.local_addr() {
        Ok(bound) => bound,
        Err(source) => {
            tracing::warn!("failed to bind");
            cleanup.shutdown_resources().await;
            return Err(ServeError::Bind { addr, source });
        }
    };
    println!("listening {bound}");
    tracing::info!(%bound, "listening");
    let force = shutdown.clone();
    let wait = shutdown.clone();
    let idle = lease.map(|path| {
        let stop = shutdown.clone();
        tokio::spawn(async move {
            let held = match super::lease::wait_for_idle(&path).await {
                Ok(held) => {
                    tracing::info!("last acp client exited");
                    Some(held)
                }
                Err(err) => {
                    tracing::warn!(error = %err, "acp lease failed");
                    None
                }
            };
            stop.cancel();
            held
        })
    });
    tokio::spawn(async move {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        loop {
            tokio::select! {
                result = tokio::signal::ctrl_c() => {
                    if result.is_err() {
                        return;
                    }
                }
                _ = async {
                    if let Some(signal) = terminate.as_mut() {
                        signal.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
            tracing::info!("shutdown requested");
            force.cancel();
        }
    });
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        shutdown.cancelled().await;
    });
    let result = tokio::select! {
        result = server => result.map_err(|source| ServeError::Serve { source }),
        () = async {
            wait.cancelled().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        } => Ok(()),
    };
    match &result {
        Ok(()) => tracing::info!("server stopped"),
        Err(err) => tracing::warn!(error = %err, "server stopped"),
    }
    cleanup.shutdown_resources().await;
    if let Some(idle) = idle {
        idle.abort();
        drop(idle.await);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::serve;

    #[tokio::test]
    async fn serve_refuses_non_loopback_without_binding() {
        let addr: SocketAddr = match "0.0.0.0:9".parse() {
            Ok(addr) => addr,
            Err(err) => panic!("static address: {err}"),
        };
        match serve(
            addr,
            "openai:gpt-6-luna",
            &[],
            "none",
            16,
            crate::config::DEFAULT_TOOL_LOOP_ROUNDS,
            &crate::config::CapabilityConfig::default(),
        )
        .await
        {
            Ok(()) => panic!("non-loopback bind was accepted"),
            Err(err) => assert_eq!(err.to_string(), "bind address is not loopback"),
        }
    }
}
