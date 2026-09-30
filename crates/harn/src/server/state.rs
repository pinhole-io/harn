use std::sync::Arc;

use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::log::EventLog;
use super::serve::ServeError;
use crate::plugins::user_input::InputBroker;
use crate::turns::{
    ApprovalPolicy, Completer, ConversationManager, ConversationManagerConfig, SuperGlueCompleter,
    TurnHub, TurnHubConfig, TurnPlugin, registry_from_with_approval,
};

/// Shared server state. One event log and the enabled plugins.
#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) server_id: String,
    pub(crate) version: &'static str,
    pub(crate) log: Arc<Mutex<EventLog>>,
    pub(crate) hub: Arc<TurnHub>,
    pub(crate) conversations: Arc<ConversationManager>,
    pub(crate) plugins: Vec<Arc<dyn TurnPlugin>>,
    /// Cancelled on Ctrl-C so open event streams can end.
    pub(crate) shutdown: CancellationToken,
}

/// Create state with the default model. Tests use this so they do not read a config file.
#[cfg(test)]
pub(crate) async fn boot_state() -> Result<AppState, ServeError> {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let completer = SuperGlueCompleter::new(
        Arc::clone(&model),
        Arc::clone(&thinking),
        crate::config::DEFAULT_MAX_TOOL_ROUNDS,
    )?;
    boot_with(Arc::new(completer), Vec::new(), model, thinking).await
}

/// Boot the production completer with `model` and the enabled plugin ids.
pub(crate) async fn boot_with_model(
    model: &str,
    plugin_ids: &[String],
    thinking: &str,
    max_tool_rounds: u32,
    capabilities: &crate::config::CapabilityConfig,
) -> Result<AppState, ServeError> {
    let model_slot = Arc::new(std::sync::Mutex::new(model.to_string()));
    let thinking_slot = Arc::new(std::sync::Mutex::new(thinking.to_string()));
    let completer = SuperGlueCompleter::new(
        Arc::clone(&model_slot),
        Arc::clone(&thinking_slot),
        max_tool_rounds,
    )?;
    let context = crate::turns::PluginContext::from_environment();
    let plugins = crate::turns::catalog_with(&context)
        .map_err(|err| ServeError::Plugins(err.message.to_string()))?
        .enable(plugin_ids)
        .map_err(|err| ServeError::Plugins(err.message.to_string()))?;
    boot_with_shared(
        Arc::new(completer),
        plugins,
        model_slot,
        thinking_slot,
        context.input,
        capabilities,
    )
    .await
}

/// Boot with a caller-supplied completer and plugin list.
#[cfg(test)]
pub(crate) async fn boot_with(
    completer: Arc<dyn Completer>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
    model: Arc<std::sync::Mutex<String>>,
    thinking: Arc<std::sync::Mutex<String>>,
) -> Result<AppState, ServeError> {
    boot_with_shared(
        completer,
        plugins,
        model,
        thinking,
        Arc::new(InputBroker::new()),
        &crate::config::CapabilityConfig::default(),
    )
    .await
}

async fn boot_with_shared(
    completer: Arc<dyn Completer>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
    model: Arc<std::sync::Mutex<String>>,
    thinking: Arc<std::sync::Mutex<String>>,
    input: Arc<InputBroker>,
    capabilities: &crate::config::CapabilityConfig,
) -> Result<AppState, ServeError> {
    let server_id = new_server_id();
    let version = env!("CARGO_PKG_VERSION");
    let mut log = EventLog::new();
    log.record_ready(&server_id, version)
        .map_err(|_| ServeError::Ready)?;
    let log = Arc::new(Mutex::new(log));
    let bus = Arc::new(crate::turns::ToolBus::new(Arc::clone(&log)));
    let workspace = crate::prompting::workspace_root();
    let approval_policy = Arc::new(ApprovalPolicy::with_rules(
        &workspace,
        crate::config::capability_rules(capabilities),
    ));
    let tools = registry_from_with_approval(
        &plugins,
        Arc::clone(&bus),
        Arc::new(approval_policy.gate(Arc::clone(&input), true)),
        &[],
    )
    .await
    .map_err(|err| ServeError::Plugins(err.message.to_string()))?;
    let unattended_tools = registry_from_with_approval(
        &plugins,
        Arc::clone(&bus),
        Arc::new(approval_policy.gate(Arc::clone(&input), false)),
        &["ask_user"],
    )
    .await
    .map_err(|err| ServeError::Plugins(err.message.to_string()))?;
    let enabled_plugins = plugins.clone();
    let initial = plugins.iter().find_map(|plugin| plugin.session());
    let conversations = Arc::new(
        ConversationManager::new(ConversationManagerConfig {
            root: crate::plugins::sessions::session_root(),
            cwd: crate::prompting::workspace_root()
                .to_string_lossy()
                .into_owned(),
            completer: Arc::clone(&completer),
            plugins: enabled_plugins.clone(),
            model: Arc::clone(&model),
            thinking: Arc::clone(&thinking),
            initial,
            approval_policy: Arc::clone(&approval_policy),
        })
        .await?,
    );
    let hub = Arc::new(TurnHub::new_with_session(TurnHubConfig {
        log: Arc::clone(&log),
        completer,
        plugins,
        tools,
        unattended_tools,
        bus,
        input,
        pending: Vec::new(),
        slots: crate::turns::ModelSlots { model, thinking },
        session: None,
    }));
    Ok(AppState {
        server_id,
        version,
        log,
        hub,
        conversations,
        plugins: enabled_plugins,
        shutdown: CancellationToken::new(),
    })
}

fn new_server_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos:x}-{n}", std::process::id())
}
