use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use charlotte::host::{
    CredentialScope, READY_PROMPT, SELECTED_TOOLS, agentic_approval_resource,
    agentic_audit_arguments, approval_detail_for_tool, bounded_environment, charlotte_retry_policy,
    fetch_approval_resource, fetch_audit_arguments, load_lockbox, parse_allowlist, ready_prompt,
    resolve_lockbox_credential, web_search_approval_resource, web_search_audit_arguments,
};
use charlotte::{
    BrowserBackendKind, BrowserConfig, BrowserHost, BrowserHostConfig, CharlotteToolLimits,
    CharlotteToolSet, RegisteredCharlotteTool, ResolvedCredential, SearchBackendKind, SearchConfig,
    ToolLlmContext, ToolRuntimeContext, UrlPolicy, charlotte_tool_specs,
};
use lockbox::Lockbox;
use serde_json::{Value, json};
use superglue::chat::ChatOptions;
use superglue::guardrails::GuardrailRegistry;
use superglue::hooks::HookRegistry;
use superglue::http::{ClientConfig, HttpClient};
use superglue::tools::{Tool, ToolInvokeError, ToolSpec};
use tokio::sync::{Mutex, watch};

use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::turns::{
    PluginSettingDefault, PluginSettingKind, PluginSettingSpec, PluginSettingValue, PluginSpec,
    PluginTool, ResolvedPluginSetting, RuntimePluginContext, RuntimeToolState, StartedRuntime,
    TurnError, TurnPlugin,
};

pub(crate) const ID: &str = "charlotte";
const DESCRIPTION: &str = "Search the public web, fetch pages, and open a browser.";

const SETTINGS: &[PluginSettingSpec] = &[
    PluginSettingSpec {
        key: "browser_backend",
        label: "Browser backend",
        description: "Browser process backend for Charlotte.",
        kind: PluginSettingKind::Choice {
            options: &["playwright", "obscura-cdp"],
        },
        default: PluginSettingDefault::Text("playwright"),
        environment: &["CHARLOTTE_BROWSER_BACKEND"],
    },
    PluginSettingSpec {
        key: "search_backend",
        label: "Search backend",
        description: "Search service used by web_search.",
        kind: PluginSettingKind::Choice {
            options: &["searxng", "browser"],
        },
        default: PluginSettingDefault::Text("searxng"),
        environment: &["CHARLOTTE_SEARCH_BACKEND"],
    },
    PluginSettingSpec {
        key: "respect_robots",
        label: "Respect robots.txt",
        description: "Require agentic_crawl to obey robots.txt.",
        kind: PluginSettingKind::Boolean,
        default: PluginSettingDefault::Boolean(true),
        environment: &[],
    },
    PluginSettingSpec {
        key: "host_allowlist",
        label: "Allowed public hosts",
        description: "Optional comma-separated host suffixes.",
        kind: PluginSettingKind::Text {
            max_bytes: 2_048,
            allow_empty: true,
        },
        default: PluginSettingDefault::Text(""),
        environment: &[],
    },
    PluginSettingSpec {
        key: "headless",
        label: "Headless browser",
        description: "Run the browser without a visible window.",
        kind: PluginSettingKind::Boolean,
        default: PluginSettingDefault::Boolean(false),
        environment: &[],
    },
    PluginSettingSpec {
        key: "max_search_results",
        label: "Maximum search results",
        description: "Maximum rows returned by web_search.",
        kind: PluginSettingKind::Integer { min: 1, max: 20 },
        default: PluginSettingDefault::Integer(8),
        environment: &[],
    },
    PluginSettingSpec {
        key: "max_crawl_pages",
        label: "Maximum crawl pages",
        description: "Maximum pages retained by agentic_crawl.",
        kind: PluginSettingKind::Integer { min: 1, max: 50 },
        default: PluginSettingDefault::Integer(50),
        environment: &[],
    },
    PluginSettingSpec {
        key: "max_crawl_steps",
        label: "Maximum crawl steps",
        description: "Maximum browser actions for agentic_crawl.",
        kind: PluginSettingKind::Integer { min: 1, max: 200 },
        default: PluginSettingDefault::Integer(50),
        environment: &[],
    },
    PluginSettingSpec {
        key: "navigation_timeout_seconds",
        label: "Navigation timeout",
        description: "Maximum time for one browser navigation.",
        kind: PluginSettingKind::Integer { min: 1, max: 120 },
        default: PluginSettingDefault::Integer(30),
        environment: &[],
    },
    PluginSettingSpec {
        key: "crawl_timeout_seconds",
        label: "Crawl timeout",
        description: "Maximum wall time for one agentic_crawl call.",
        kind: PluginSettingKind::Integer { min: 1, max: 300 },
        default: PluginSettingDefault::Integer(180),
        environment: &[],
    },
];
const SPEC: PluginSpec = PluginSpec::new(ID, DESCRIPTION).with_settings(SETTINGS);

pub(crate) struct Charlotte {
    host: Option<BrowserHost>,
    browser: BrowserConfig,
    search: SearchConfig,
    limits: CharlotteToolLimits,
    http: Option<HttpClient>,
    lockbox: Option<Arc<Lockbox>>,
    ready_prompt: String,
}

impl Charlotte {
    pub(crate) fn metadata() -> Self {
        Self {
            host: None,
            browser: BrowserConfig::default(),
            search: SearchConfig::default(),
            limits: CharlotteToolLimits::default(),
            http: None,
            lockbox: None,
            ready_prompt: READY_PROMPT.to_string(),
        }
    }

    pub(crate) async fn start(
        settings: &BTreeMap<String, ResolvedPluginSetting>,
    ) -> Result<Self, String> {
        let backend = match text_setting(settings, "browser_backend")? {
            "playwright" => BrowserBackendKind::Playwright,
            "obscura-cdp" => BrowserBackendKind::ObscuraCdp,
            other => {
                return Err(format!("Charlotte browser backend {other} is invalid"));
            }
        };
        let search_backend = match text_setting(settings, "search_backend")? {
            "searxng" => SearchBackendKind::Searxng,
            "browser" => SearchBackendKind::Browser,
            other => {
                return Err(format!("Charlotte search backend {other} is invalid"));
            }
        };
        let allow_host_suffixes =
            parse_allowlist(&text_setting(settings, "host_allowlist")?).map_err(str::to_string)?;
        let headless = bool_setting(settings, "headless")?;
        let mut browser = BrowserConfig {
            headless,
            navigation_timeout: Duration::from_secs(integer_setting(
                settings,
                "navigation_timeout_seconds",
            )? as u64),
            url_policy: UrlPolicy {
                allow_host_suffixes,
                block_private_ips: true,
            },
            ..BrowserConfig::default()
        };
        if let Some(path) = env_setting("CHARLOTTE_STORAGE_STATE_PATH", 4_096)? {
            browser.storage_state_path = Some(PathBuf::from(path));
        }

        let search_url = env_setting("CHARLOTTE_SEARXNG_URL", 4_096)?
            .unwrap_or_else(|| charlotte::search::DEFAULT_SEARXNG_URL.to_string());
        let searxng_timeout = charlotte::search::searxng_request_timeout_from_env()
            .map_err(|err| err.to_string())?;
        let search = SearchConfig::new(search_backend, search_url, Duration::from_secs(1))
            .with_searxng_request_timeout(searxng_timeout);
        let limits = CharlotteToolLimits {
            max_search_results: integer_setting(settings, "max_search_results")? as usize,
            max_crawl_pages: integer_setting(settings, "max_crawl_pages")? as usize,
            max_crawl_steps: integer_setting(settings, "max_crawl_steps")? as usize,
            crawl_timeout: Duration::from_secs(
                integer_setting(settings, "crawl_timeout_seconds")? as u64
            ),
            respect_robots: bool_setting(settings, "respect_robots")?,
        };
        let cdp_endpoint = env_setting("OBSCURA_CDP_URL", 4_096)?.map(Into::into);
        let lockbox = load_lockbox().map_err(str::to_string)?;
        let ready_prompt = ready_prompt(lockbox.as_deref(), &CredentialScope::All);
        let host = BrowserHost::start(BrowserHostConfig {
            backend,
            browser: browser.clone(),
            cdp_endpoint,
        })
        .await
        .map_err(|err| format!("browser host failed: {}", crate::fault::safe_error(&err)))?;
        let http = HttpClient::new(ClientConfig::default())
            .map_err(|err| format!("HTTP client failed: {}", crate::fault::safe_error(&err)))?;
        Ok(Self {
            host: Some(host),
            browser,
            search,
            limits,
            http: Some(http),
            lockbox,
            ready_prompt,
        })
    }
}

impl TurnPlugin for Charlotte {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn start_runtime<'a>(
        &'a self,
        context: &'a RuntimePluginContext,
    ) -> Pin<Box<dyn Future<Output = Result<StartedRuntime, TurnError>> + Send + 'a>> {
        Box::pin(async move {
            if !context.primary_conversation {
                return Ok(StartedRuntime::Replace(Arc::new(CharlotteNoop)));
            }
            let Some(host) = &self.host else {
                return Ok(StartedRuntime::Replace(Arc::new(CharlotteNoop)));
            };
            let Some(http) = &self.http else {
                return Err(TurnError {
                    message: "Charlotte HTTP client is unavailable",
                });
            };
            let specs =
                charlotte_tool_specs(SELECTED_TOOLS, &self.limits).map_err(|_| TurnError {
                    message: "Charlotte tools are unavailable",
                })?;
            let runtime_context = Arc::new(HarnToolRuntimeContext::new(
                Arc::clone(&context.tool_state),
                http.clone(),
                self.lockbox.clone(),
            ));
            let backend = Arc::new(BrowserCharlotteBackend {
                host: host.clone(),
                browser: self.browser.clone(),
                search: self.search.clone(),
                limits: self.limits.clone(),
                http: http.clone(),
                runtime_context,
            });
            let activation = Arc::new(CharlotteActivation::new(backend));
            let tools = specs
                .into_iter()
                .map(|spec| {
                    charlotte_registration(Arc::new(CharlotteDelegateTool {
                        name: spec.name.clone(),
                        spec,
                        activation: Arc::clone(&activation),
                    }))
                })
                .collect();
            Ok(StartedRuntime::Replace(Arc::new(CharlotteRuntime {
                activation,
                tools,
                ready_prompt: self.ready_prompt.clone(),
            })))
        })
    }

    fn shutdown(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            if let Some(host) = &self.host {
                let _ = host.close().await;
            }
        })
    }
}

struct CharlotteNoop;

impl TurnPlugin for CharlotteNoop {
    fn spec(&self) -> PluginSpec {
        SPEC
    }
}

struct CharlotteRuntime {
    activation: Arc<CharlotteActivation>,
    tools: Vec<PluginTool>,
    ready_prompt: String,
}

impl TurnPlugin for CharlotteRuntime {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        self.tools.clone()
    }

    fn contribute_prompt<'a>(
        &'a self,
        _context: &'a PromptContext<'_>,
        slots: &'a mut PromptSlots,
    ) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send + 'a>> {
        Box::pin(async move {
            if matches!(
                self.activation.status(),
                ActivationStatus::Disabling | ActivationStatus::Closed
            ) {
                return Ok(());
            }
            slots.add(PromptSlot::StablePlugin, self.ready_prompt.as_str())
        })
    }

    fn focus_lost(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            self.activation.disable().await;
        })
    }

    fn shutdown(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            self.activation.close().await;
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum ActivationStatus {
    Disabled = 0,
    Starting = 1,
    Ready = 2,
    Disabling = 3,
    Closed = 4,
}

impl ActivationStatus {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Starting,
            2 => Self::Ready,
            3 => Self::Disabling,
            4 => Self::Closed,
            _ => Self::Disabled,
        }
    }
}

enum ActivationLifecycle {
    Disabled,
    Starting,
    Ready(Arc<dyn ActiveCharlotteTools>),
    Disabling,
    Closed,
}

struct ReadyCharlotteTools {
    tool_set: CharlotteToolSet,
    tools: BTreeMap<String, RegisteredCharlotteTool>,
}

#[async_trait::async_trait]
trait ActiveCharlotteTools: Send + Sync {
    fn tool(&self, name: &str) -> Option<Arc<dyn Tool>>;

    async fn close(&self);
}

#[async_trait::async_trait]
impl ActiveCharlotteTools for ReadyCharlotteTools {
    fn tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools
            .get(name)
            .map(|registration| Arc::clone(&registration.tool))
    }

    async fn close(&self) {
        let _ = self.tool_set.close().await;
    }
}

#[async_trait::async_trait]
trait CharlotteActivationBackend: Send + Sync {
    async fn initialize(&self) -> Result<Arc<dyn ActiveCharlotteTools>, ToolInvokeError>;

    /// Public-web search that does not open the headed browser.
    async fn web_search(&self, arguments: Value) -> Result<Value, ToolInvokeError>;

    /// Public-web fetch that does not open the headed browser.
    async fn fetch(&self, arguments: Value) -> Result<Value, ToolInvokeError>;
}

struct BrowserCharlotteBackend {
    host: BrowserHost,
    browser: BrowserConfig,
    search: SearchConfig,
    limits: CharlotteToolLimits,
    http: HttpClient,
    runtime_context: Arc<dyn ToolRuntimeContext>,
}

#[async_trait::async_trait]
impl CharlotteActivationBackend for BrowserCharlotteBackend {
    async fn initialize(&self) -> Result<Arc<dyn ActiveCharlotteTools>, ToolInvokeError> {
        let browser = self
            .host
            .open_session()
            .await
            .map_err(|_| activation_failed())?;
        let cleanup = browser.clone();
        let tool_set = CharlotteToolSet::build_with_limits(
            browser,
            &self.browser,
            &self.search,
            &self.http,
            Some(Arc::clone(&self.runtime_context)),
            SELECTED_TOOLS,
            self.limits.clone(),
        )
        .map_err(|_| activation_failed());
        let tool_set = match tool_set {
            Ok(tool_set) => tool_set,
            Err(error) => {
                let _ = cleanup.close().await;
                return Err(error);
            }
        };
        let tools = tool_set
            .tools()
            .into_iter()
            .map(|registration| (registration.tool.spec().name, registration))
            .collect();
        Ok(Arc::new(ReadyCharlotteTools { tool_set, tools }))
    }

    async fn web_search(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        // Browser search navigates a page. Do not open a window for it.
        if self.search.backend == SearchBackendKind::Browser {
            return Err(ToolInvokeError::handler(
                "The headed browser opens only for agentic_crawl.",
                Some("browser_not_open".to_string()),
            ));
        }
        let Some(query) = arguments.get("query").and_then(Value::as_str) else {
            return Err(ToolInvokeError::handler(
                "missing string field: query",
                None,
            ));
        };
        if query.trim().is_empty() || query.chars().count() > 2_000 {
            return Err(ToolInvokeError::handler(
                "search query length is invalid",
                None,
            ));
        }
        let max_results = arguments
            .get("max_results")
            .and_then(Value::as_u64)
            .unwrap_or(8)
            .clamp(1, self.limits.max_search_results as u64) as usize;
        charlotte::web_search(&self.http, None, &self.search, query, max_results)
            .await
            .map_err(|err| ToolInvokeError::handler(err.to_string(), None))
    }

    async fn fetch(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let Some(url) = arguments.get("url").and_then(Value::as_str) else {
            return Err(ToolInvokeError::handler("missing string field: url", None));
        };
        charlotte::fetch_url(&self.http, &self.browser.url_policy, url)
            .await
            .map_err(|err| ToolInvokeError::handler(err.to_string(), None))
    }
}

const INITIALIZATION_TIMEOUT: Duration = Duration::from_secs(30);
const FAULT_NONE: u8 = 0;
const FAULT_FAILED: u8 = 1;
const FAULT_TIMED_OUT: u8 = 2;

struct CharlotteActivation {
    backend: Arc<dyn CharlotteActivationBackend>,
    lifecycle: Mutex<ActivationLifecycle>,
    status: AtomicU8,
    failure: AtomicU8,
    timeout: Duration,
    changes: watch::Sender<u64>,
}

enum ActivationStart {
    Ready(Arc<dyn ActiveCharlotteTools>),
    Failed,
    TimedOut,
}

impl CharlotteActivation {
    fn new(backend: Arc<dyn CharlotteActivationBackend>) -> Self {
        Self::with_timeout(backend, INITIALIZATION_TIMEOUT)
    }

    fn with_timeout(backend: Arc<dyn CharlotteActivationBackend>, timeout: Duration) -> Self {
        let (changes, _) = watch::channel(0);
        Self {
            backend,
            lifecycle: Mutex::new(ActivationLifecycle::Disabled),
            status: AtomicU8::new(ActivationStatus::Disabled as u8),
            failure: AtomicU8::new(FAULT_NONE),
            timeout,
            changes,
        }
    }

    fn status(&self) -> ActivationStatus {
        ActivationStatus::from_u8(self.status.load(Ordering::Acquire))
    }

    async fn activate(self: &Arc<Self>) -> Result<Value, ToolInvokeError> {
        let mut changes = self.changes.subscribe();
        let starts_activation = {
            let mut lifecycle = self.lifecycle.lock().await;
            match &*lifecycle {
                ActivationLifecycle::Disabled => {
                    *lifecycle = ActivationLifecycle::Starting;
                    self.status
                        .store(ActivationStatus::Starting as u8, Ordering::Release);
                    true
                }
                ActivationLifecycle::Starting => false,
                ActivationLifecycle::Ready(_) => return Ok(activation_result()),
                ActivationLifecycle::Disabling => false,
                ActivationLifecycle::Closed => return Err(activation_closed()),
            }
        };

        if starts_activation {
            let activation = Arc::clone(self);
            tokio::spawn(async move {
                activation.run_activation().await;
            });
        }

        changes.changed().await.map_err(|_| activation_closed())?;
        match self.status() {
            ActivationStatus::Ready => Ok(activation_result()),
            ActivationStatus::Closed => Err(activation_closed()),
            ActivationStatus::Disabled => Err(self.failure_error()),
            ActivationStatus::Starting | ActivationStatus::Disabling => Err(activation_failed()),
        }
    }

    fn failure_error(&self) -> ToolInvokeError {
        if self.failure.load(Ordering::Acquire) == FAULT_TIMED_OUT {
            activation_timed_out()
        } else {
            activation_failed()
        }
    }

    async fn run_activation(self: Arc<Self>) {
        let initialized = match tokio::time::timeout(self.timeout, self.backend.initialize()).await
        {
            Ok(Ok(ready)) => ActivationStart::Ready(ready),
            Ok(Err(_)) => ActivationStart::Failed,
            Err(_) => ActivationStart::TimedOut,
        };
        let mut lifecycle = self.lifecycle.lock().await;
        if !matches!(*lifecycle, ActivationLifecycle::Starting) {
            drop(lifecycle);
            if let ActivationStart::Ready(ready) = initialized {
                ready.close().await;
            }
            return;
        }
        match initialized {
            ActivationStart::Ready(ready) => {
                self.failure.store(FAULT_NONE, Ordering::Release);
                *lifecycle = ActivationLifecycle::Ready(ready);
                self.status
                    .store(ActivationStatus::Ready as u8, Ordering::Release);
                self.signal_change();
            }
            ActivationStart::Failed => {
                self.failure.store(FAULT_FAILED, Ordering::Release);
                *lifecycle = ActivationLifecycle::Disabled;
                self.status
                    .store(ActivationStatus::Disabled as u8, Ordering::Release);
                self.signal_change();
            }
            ActivationStart::TimedOut => {
                self.failure.store(FAULT_TIMED_OUT, Ordering::Release);
                *lifecycle = ActivationLifecycle::Disabled;
                self.status
                    .store(ActivationStatus::Disabled as u8, Ordering::Release);
                self.signal_change();
            }
        }
    }

    async fn web_search(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        self.backend.web_search(arguments).await
    }

    async fn fetch(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        self.backend.fetch(arguments).await
    }

    async fn call(&self, name: &str, arguments: Value) -> Result<Value, ToolInvokeError> {
        let tool = {
            let lifecycle = self.lifecycle.lock().await;
            let ActivationLifecycle::Ready(ready) = &*lifecycle else {
                return Err(ToolInvokeError::UnknownTool {
                    name: name.to_string(),
                });
            };
            ready
                .tool(name)
                .ok_or_else(|| ToolInvokeError::UnknownTool {
                    name: name.to_string(),
                })?
        };
        tool.call(arguments).await
    }

    async fn disable(&self) {
        loop {
            let mut changes = self.changes.subscribe();
            let ready = {
                let mut lifecycle = self.lifecycle.lock().await;
                match &*lifecycle {
                    ActivationLifecycle::Starting | ActivationLifecycle::Disabling => None,
                    ActivationLifecycle::Ready(ready) => {
                        let ready = Arc::clone(ready);
                        *lifecycle = ActivationLifecycle::Disabling;
                        self.status
                            .store(ActivationStatus::Disabling as u8, Ordering::Release);
                        self.signal_change();
                        Some(ready)
                    }
                    ActivationLifecycle::Disabled | ActivationLifecycle::Closed => return,
                }
            };
            if let Some(ready) = ready {
                ready.close().await;
                let mut lifecycle = self.lifecycle.lock().await;
                if matches!(*lifecycle, ActivationLifecycle::Disabling) {
                    *lifecycle = ActivationLifecycle::Disabled;
                    self.status
                        .store(ActivationStatus::Disabled as u8, Ordering::Release);
                    self.signal_change();
                }
                return;
            }
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    async fn close(&self) {
        loop {
            let mut changes = self.changes.subscribe();
            let ready = {
                let mut lifecycle = self.lifecycle.lock().await;
                match &*lifecycle {
                    ActivationLifecycle::Starting | ActivationLifecycle::Disabling => None,
                    ActivationLifecycle::Ready(ready) => {
                        let ready = Arc::clone(ready);
                        *lifecycle = ActivationLifecycle::Closed;
                        self.status
                            .store(ActivationStatus::Closed as u8, Ordering::Release);
                        self.signal_change();
                        Some(ready)
                    }
                    ActivationLifecycle::Disabled => {
                        *lifecycle = ActivationLifecycle::Closed;
                        self.status
                            .store(ActivationStatus::Closed as u8, Ordering::Release);
                        self.signal_change();
                        return;
                    }
                    ActivationLifecycle::Closed => return,
                }
            };
            if let Some(ready) = ready {
                ready.close().await;
                return;
            }
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    fn signal_change(&self) {
        self.changes
            .send_modify(|version| *version = version.wrapping_add(1));
    }
}

struct CharlotteDelegateTool {
    name: String,
    spec: ToolSpec,
    activation: Arc<CharlotteActivation>,
}

#[async_trait::async_trait]
impl Tool for CharlotteDelegateTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn is_available(&self) -> bool {
        !matches!(
            self.activation.status(),
            ActivationStatus::Disabling | ActivationStatus::Closed
        )
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        // Only `agentic_crawl` starts the headed browser.
        if self.name == "agentic_crawl" && self.activation.status() != ActivationStatus::Ready {
            let _ = self.activation.activate().await?;
        }
        if self.name == "web_search" && self.activation.status() != ActivationStatus::Ready {
            return self.activation.web_search(arguments).await;
        }
        if self.name == "fetch" && self.activation.status() != ActivationStatus::Ready {
            return self.activation.fetch(arguments).await;
        }
        self.activation.call(&self.name, arguments).await
    }
}

fn charlotte_registration(tool: Arc<dyn Tool>) -> PluginTool {
    let name = tool.spec().name;
    let mut registration = PluginTool::new(tool);
    registration.retry_policy = charlotte_retry_policy();
    registration.skip_approvals_allowed = false;
    // `agentic_crawl` opens the headed browser. `web_search` and `fetch` do not.
    registration.exact_unattended_rule = true;
    registration.approval_detail = approval_detail_for_tool(&name);
    match name.as_str() {
        "web_search" => {
            registration.approval_resource = Some(Arc::new(web_search_approval_resource));
            registration.audit_arguments = Some(Arc::new(web_search_audit_arguments));
        }
        "fetch" => {
            registration.approval_resource = Some(Arc::new(fetch_approval_resource));
            registration.audit_arguments = Some(Arc::new(fetch_audit_arguments));
        }
        "agentic_crawl" => {
            registration.approval_resource = Some(Arc::new(agentic_approval_resource));
            registration.audit_arguments = Some(Arc::new(agentic_audit_arguments));
        }
        _ => {}
    }
    registration
}

fn activation_result() -> Value {
    json!({
        "ok": true,
        "status": "ready",
        "available_tools": ["web_search", "agentic_crawl"],
        "message": "The headed browser is ready."
    })
}

fn activation_failed() -> ToolInvokeError {
    ToolInvokeError::handler(
        "headed browser activation failed",
        Some("browser_activation_failed".to_string()),
    )
}

fn activation_timed_out() -> ToolInvokeError {
    ToolInvokeError::handler(
        "headed browser activation timed out",
        Some("browser_activation_timed_out".to_string()),
    )
}

fn activation_closed() -> ToolInvokeError {
    ToolInvokeError::handler(
        "headed browser runtime is closed",
        Some("browser_runtime_closed".to_string()),
    )
}

struct HarnToolRuntimeContext {
    state: Arc<RuntimeToolState>,
    http: HttpClient,
    hooks: Arc<HookRegistry>,
    guardrails: Arc<GuardrailRegistry>,
    lockbox: Option<Arc<Lockbox>>,
}

impl HarnToolRuntimeContext {
    fn new(state: Arc<RuntimeToolState>, http: HttpClient, lockbox: Option<Arc<Lockbox>>) -> Self {
        Self {
            state,
            http,
            hooks: Arc::new(HookRegistry::new()),
            guardrails: Arc::new(GuardrailRegistry::new()),
            lockbox,
        }
    }
}

impl ToolRuntimeContext for HarnToolRuntimeContext {
    fn llm_context(&self) -> Result<Option<ToolLlmContext>, ToolInvokeError> {
        let thinking = self.state.thinking();
        let mut options = ChatOptions::new("https://api.openai.com", "", self.state.model());
        options.provider_credentials = Some(Arc::new(crate::turns::provider_credentials()));
        options.reasoning_effort = Some(thinking.clone());
        options.extra_json = Some(serde_json::json!({ "reasoning_effort": thinking }));
        options.cancel = self.state.cancellation();
        Ok(Some(ToolLlmContext {
            http: self.http.clone(),
            hooks: Arc::clone(&self.hooks),
            guardrails: Arc::clone(&self.guardrails),
            options,
        }))
    }

    fn cancelled(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let cancellation = self.state.cancellation();
        Box::pin(async move {
            match cancellation {
                Some(token) => token.cancelled().await,
                None => std::future::pending().await,
            }
        })
    }

    fn resolve_credential<'a>(
        &'a self,
        alias: &'a str,
        seed_url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<ResolvedCredential, ToolInvokeError>> + Send + 'a>>
    {
        Box::pin(resolve_lockbox_credential(
            self.lockbox.as_deref(),
            alias,
            seed_url,
        ))
    }
}

fn text_setting<'a>(
    settings: &'a BTreeMap<String, ResolvedPluginSetting>,
    key: &str,
) -> Result<&'a str, String> {
    match settings.get(key).map(|setting| &setting.value) {
        Some(PluginSettingValue::Text(value)) => Ok(value),
        _ => Err(format!("Charlotte setting {key} is invalid")),
    }
}

fn env_setting(name: &str, max_bytes: usize) -> Result<Option<String>, String> {
    bounded_environment(name, max_bytes)
        .map_err(|_| format!("Charlotte environment setting {name} is invalid"))
}

fn bool_setting(
    settings: &BTreeMap<String, ResolvedPluginSetting>,
    key: &str,
) -> Result<bool, String> {
    match settings.get(key).map(|setting| &setting.value) {
        Some(PluginSettingValue::Boolean(value)) => Ok(*value),
        _ => Err(format!("Charlotte setting {key} is invalid")),
    }
}

fn integer_setting(
    settings: &BTreeMap<String, ResolvedPluginSetting>,
    key: &str,
) -> Result<i64, String> {
    match settings.get(key).map(|setting| &setting.value) {
        Some(PluginSettingValue::Integer(value)) => Ok(*value),
        _ => Err(format!("Charlotte setting {key} is invalid")),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::prompting::PromptBuilder;
    use lockbox::{MemoryProvider, ProviderRegistry};

    use super::*;

    struct FakeWebTool;

    fn test_lockbox() -> (PathBuf, Lockbox, MemoryProvider) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);

        let directory = std::env::temp_dir().join(format!(
            "harn-lockbox-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        assert!(fs::create_dir_all(&directory).is_ok());
        let path = directory.join("credentials.toml");
        assert!(
            fs::write(
                &path,
                r#"
[[profile]]
alias = "example-login"
provider = "onepassword"
origins = ["https://example.com", "https://accounts.example.com"]
[profile.fields]
password = "password-ref"
username = "username-ref"
"#,
            )
            .is_ok()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert!(fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).is_ok());
        }
        let provider = MemoryProvider::new();
        provider.insert("password-ref", "marker-password");
        provider.insert("username-ref", "marker-user");
        let mut providers = ProviderRegistry::new();
        assert!(providers.register(Arc::new(provider.clone())).is_ok());
        let Ok(lockbox) = Lockbox::load(&path, providers) else {
            panic!("load test lockbox");
        };
        (directory, lockbox, provider)
    }

    #[async_trait::async_trait]
    impl Tool for FakeWebTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("web_search", json!({"type": "object"}))
        }

        async fn call(&self, _arguments: Value) -> Result<Value, ToolInvokeError> {
            Ok(json!({"ok": true}))
        }
    }

    struct FakeActiveTools {
        closed: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl ActiveCharlotteTools for FakeActiveTools {
        fn tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
            matches!(name, "web_search" | "fetch" | "agentic_crawl")
                .then(|| Arc::new(FakeWebTool) as Arc<dyn Tool>)
        }

        async fn close(&self) {
            self.closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct FakeBackend {
        attempts: Arc<AtomicUsize>,
        failures: Arc<AtomicUsize>,
        closed: Arc<AtomicUsize>,
    }

    struct CountingBackend {
        inner: BrowserCharlotteBackend,
        attempts: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl CharlotteActivationBackend for CountingBackend {
        async fn initialize(&self) -> Result<Arc<dyn ActiveCharlotteTools>, ToolInvokeError> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            self.inner.initialize().await
        }

        async fn web_search(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
            self.inner.web_search(arguments).await
        }

        async fn fetch(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
            self.inner.fetch(arguments).await
        }
    }

    struct NoLlmRuntime;

    impl ToolRuntimeContext for NoLlmRuntime {
        fn llm_context(&self) -> Result<Option<ToolLlmContext>, ToolInvokeError> {
            Ok(None)
        }
    }

    #[async_trait::async_trait]
    impl CharlotteActivationBackend for FakeBackend {
        async fn initialize(&self) -> Result<Arc<dyn ActiveCharlotteTools>, ToolInvokeError> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            let failed = self
                .failures
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok();
            if failed {
                return Err(activation_failed());
            }
            Ok(Arc::new(FakeActiveTools {
                closed: Arc::clone(&self.closed),
            }))
        }

        async fn web_search(&self, _arguments: Value) -> Result<Value, ToolInvokeError> {
            Ok(json!({"ok": true}))
        }

        async fn fetch(&self, _arguments: Value) -> Result<Value, ToolInvokeError> {
            Ok(json!({"ok": true, "text": "# ok", "truncated": false}))
        }
    }

    fn fake_activation(
        failures: usize,
    ) -> (Arc<CharlotteActivation>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let attempts = Arc::new(AtomicUsize::new(0));
        let closed = Arc::new(AtomicUsize::new(0));
        let backend = Arc::new(FakeBackend {
            attempts: Arc::clone(&attempts),
            failures: Arc::new(AtomicUsize::new(failures)),
            closed: Arc::clone(&closed),
        });
        (
            Arc::new(CharlotteActivation::new(backend)),
            attempts,
            closed,
        )
    }

    #[test]
    fn allowlist_rejects_wildcards_and_bounds_hosts() {
        assert!(parse_allowlist("example.com, docs.example.com").is_ok());
        assert!(parse_allowlist("*.example.com").is_err());
        assert!(parse_allowlist(&"a".repeat(254)).is_err());
    }

    #[test]
    fn harn_profile_selects_web_search_fetch_and_agentic_crawl() {
        let names = SELECTED_TOOLS
            .iter()
            .map(|tool| tool.name())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["web_search", "fetch", "agentic_crawl"]);
    }

    #[tokio::test]
    async fn agentic_crawl_opens_the_browser_and_web_search_does_not() {
        let (activation, attempts, closed) = fake_activation(0);
        let registry = superglue::tools::ToolRegistry::new();
        assert!(
            registry
                .register(Arc::new(CharlotteDelegateTool {
                    name: "web_search".to_string(),
                    spec: ToolSpec::new("web_search", json!({"type": "object"})),
                    activation: Arc::clone(&activation),
                }))
                .await
                .is_ok()
        );
        assert!(
            registry
                .register(Arc::new(CharlotteDelegateTool {
                    name: "fetch".to_string(),
                    spec: ToolSpec::new("fetch", json!({"type": "object"})),
                    activation: Arc::clone(&activation),
                }))
                .await
                .is_ok()
        );
        assert!(
            registry
                .register(Arc::new(CharlotteDelegateTool {
                    name: "agentic_crawl".to_string(),
                    spec: ToolSpec::new("agentic_crawl", json!({"type": "object"})),
                    activation: Arc::clone(&activation),
                }))
                .await
                .is_ok()
        );

        assert_eq!(
            registry
                .list_specs()
                .await
                .into_iter()
                .map(|spec| spec.name)
                .collect::<Vec<_>>(),
            ["agentic_crawl", "fetch", "web_search"]
        );
        let (first, second) = tokio::join!(
            registry.invoke("web_search", json!({})),
            registry.invoke("fetch", json!({"url": "https://example.com"}))
        );
        assert!(first.is_ok(), "{first:?}");
        assert!(second.is_ok(), "{second:?}");
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        assert_eq!(activation.status(), ActivationStatus::Disabled);

        let (crawl_a, crawl_b) = tokio::join!(
            registry.invoke("agentic_crawl", json!({})),
            registry.invoke("agentic_crawl", json!({}))
        );
        assert!(crawl_a.is_ok(), "{crawl_a:?}");
        assert!(crawl_b.is_ok(), "{crawl_b:?}");
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(activation.status(), ActivationStatus::Ready);

        activation.close().await;
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        assert!(registry.list_specs().await.is_empty());
    }

    struct HangingBackend;

    #[async_trait::async_trait]
    impl CharlotteActivationBackend for HangingBackend {
        async fn initialize(&self) -> Result<Arc<dyn ActiveCharlotteTools>, ToolInvokeError> {
            std::future::pending().await
        }

        async fn web_search(&self, _arguments: Value) -> Result<Value, ToolInvokeError> {
            Err(activation_failed())
        }

        async fn fetch(&self, _arguments: Value) -> Result<Value, ToolInvokeError> {
            Err(activation_failed())
        }
    }

    #[tokio::test]
    async fn initialization_timeout_fails_closed() {
        let activation = Arc::new(CharlotteActivation::with_timeout(
            Arc::new(HangingBackend),
            Duration::from_millis(20),
        ));
        let error = match activation.activate().await {
            Ok(_) => panic!("activation succeeded"),
            Err(error) => error,
        };
        match error {
            ToolInvokeError::HandlerFailed { message, .. } => {
                assert_eq!(message, "headed browser activation timed out");
            }
            other => panic!("unexpected error: {other}"),
        }
        assert_eq!(activation.status(), ActivationStatus::Disabled);
        activation.close().await;
    }

    #[tokio::test]
    async fn failed_activation_rolls_back_and_can_retry() {
        let (activation, attempts, _) = fake_activation(1);
        assert!(activation.activate().await.is_err());
        assert_eq!(activation.status(), ActivationStatus::Disabled);
        assert!(activation.activate().await.is_ok());
        assert_eq!(activation.status(), ActivationStatus::Ready);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        activation.close().await;
    }

    #[tokio::test]
    async fn focus_loss_disables_the_context_and_allows_reactivation() {
        let (activation, attempts, closed) = fake_activation(0);
        let runtime = CharlotteRuntime {
            activation: Arc::clone(&activation),
            tools: Vec::new(),
            ready_prompt: READY_PROMPT.to_string(),
        };

        assert!(activation.activate().await.is_ok());
        runtime.focus_lost().await;
        assert_eq!(activation.status(), ActivationStatus::Disabled);
        assert_eq!(closed.load(Ordering::SeqCst), 1);

        assert!(activation.activate().await.is_ok());
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        activation.close().await;
        assert_eq!(closed.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn prompt_changes_after_activation() {
        let (activation, _, _) = fake_activation(0);
        let runtime = CharlotteRuntime {
            activation: Arc::clone(&activation),
            tools: Vec::new(),
            ready_prompt: READY_PROMPT.to_string(),
        };
        let context = PromptContext {
            user_text: "research",
            system_note: "",
            current_time: jiff::Timestamp::now(),
        };
        let mut initial_slots = PromptSlots::new();
        assert!(
            runtime
                .contribute_prompt(&context, &mut initial_slots)
                .await
                .is_ok()
        );
        let Ok(initial) = PromptBuilder::new(context, initial_slots).build() else {
            panic!("build initial prompt");
        };
        let initial = initial.joined();
        assert!(initial.contains("`agentic_crawl` opens one visible browser"));
        assert!(initial.contains("Do not spawn agents for public-web search"));
        assert!(initial.contains("`web_search` for bounded"));
        assert!(initial.contains("returns Markdown"));
        assert!(initial.contains("Prefer snippets"));
        assert!(initial.contains("Prefer `fetch` before `agentic_crawl`"));
        activation.close().await;
    }

    #[tokio::test]
    async fn fetch_approval_stays_on_public_web_and_audits_host_only() {
        struct FetchTool;
        #[async_trait::async_trait]
        impl Tool for FetchTool {
            fn spec(&self) -> ToolSpec {
                ToolSpec::new("fetch", json!({"type": "object"}))
            }

            async fn call(&self, _arguments: Value) -> Result<Value, ToolInvokeError> {
                Ok(json!({}))
            }
        }

        let (activation, _, _) = fake_activation(0);
        let registration = charlotte_registration(Arc::new(FetchTool));
        let Some(resource) = registration.approval_resource.as_ref() else {
            panic!("missing approval resource");
        };
        assert_eq!(resource(&json!({})), "search://public-web");
        let Some(audit) = registration.audit_arguments.as_ref() else {
            panic!("missing audit projector");
        };
        assert_eq!(
            audit(&json!({"url": "https://example.com/path?secret=1"})),
            json!({"host": "example.com"})
        );
        activation.close().await;
    }

    #[tokio::test]
    async fn web_search_approval_stays_on_public_web() {
        let (activation, _, _) = fake_activation(0);
        let registration = charlotte_registration(Arc::new(FakeWebTool));
        assert!(!registration.skip_approvals_allowed);
        assert!(registration.exact_unattended_rule);
        let Some(resource) = registration.approval_resource.as_ref() else {
            panic!("missing approval resource");
        };
        assert_eq!(resource(&json!({})), "search://public-web");
        assert!(activation.activate().await.is_ok());
        assert_eq!(resource(&json!({})), "search://public-web");
        activation.close().await;
    }

    #[tokio::test]
    async fn charlotte_policy_redacts_sensitive_arguments() {
        struct AgenticTool;
        #[async_trait::async_trait]
        impl Tool for AgenticTool {
            fn spec(&self) -> ToolSpec {
                ToolSpec::new("agentic_crawl", json!({"type": "object"}))
            }

            async fn call(&self, _arguments: Value) -> Result<Value, ToolInvokeError> {
                Ok(json!({}))
            }
        }

        let (activation, _, _) = fake_activation(0);
        let pending = charlotte_registration(Arc::new(AgenticTool));
        let Some(pending_resource) = pending.approval_resource.as_ref() else {
            panic!("missing approval resource");
        };
        assert_eq!(activation.status(), ActivationStatus::Disabled);
        assert_eq!(
            pending_resource(&json!({
                "seed_url": "https://example.com/private?token=marker",
                "credential": "example-login"
            })),
            "credential://example-login/https://example.com"
        );
        assert_eq!(
            pending_resource(&json!({"seed_url": "https://example.com/private?token=marker"})),
            "https://example.com"
        );
        assert!(activation.activate().await.is_ok());
        let registration = charlotte_registration(Arc::new(AgenticTool));
        assert!(registration.exact_unattended_rule);
        let arguments = json!({
            "seed_url": "https://example.com/private?token=marker",
            "goal": "marker goal",
            "inputs": {"password": "marker password"},
            "max_pages": 4
        });
        let Some(resource_projector) = registration.approval_resource.as_ref() else {
            panic!("missing approval resource");
        };
        let Some(audit_projector) = registration.audit_arguments.as_ref() else {
            panic!("missing audit projector");
        };
        let resource = resource_projector(&arguments);
        let audit = audit_projector(&arguments).to_string();
        assert_eq!(resource, "https://example.com");
        assert!(audit.contains("\"max_pages\":4"));
        assert!(!audit.contains("marker"));

        let credential_arguments = json!({
            "seed_url": "https://example.com/login?token=marker",
            "goal": "sign in",
            "credential": "example-login"
        });
        assert_eq!(
            resource_projector(&credential_arguments),
            "credential://example-login/https://example.com"
        );
        let credential_audit = audit_projector(&credential_arguments).to_string();
        assert!(credential_audit.contains("example-login"));
        assert!(!credential_audit.contains("marker"));
        activation.close().await;
    }

    #[tokio::test]
    async fn lockbox_resolution_checks_origin_before_reading_values() {
        let (directory, lockbox, provider) = test_lockbox();
        assert!(
            resolve_lockbox_credential(
                Some(&lockbox),
                "example-login",
                "https://wrong.example/login"
            )
            .await
            .is_err()
        );
        assert_eq!(provider.read_count(), 0);

        let resolved = resolve_lockbox_credential(
            Some(&lockbox),
            "example-login",
            "https://example.com/login",
        )
        .await;
        let Ok(resolved) = resolved else {
            panic!("resolve test credential");
        };
        assert_eq!(resolved.origins, vec!["https://example.com"]);
        assert_eq!(resolved.inputs.len(), 2);
        let debug = format!("{resolved:?}");
        assert!(!debug.contains("marker-user"));
        assert!(!debug.contains("marker-password"));
        assert_eq!(provider.read_count(), 2);

        let dotted = resolve_lockbox_credential(
            Some(&lockbox),
            "example-login",
            "https://example.com./login",
        )
        .await;
        let Ok(dotted) = dotted else {
            panic!("resolve trailing-dot credential");
        };
        assert_eq!(dotted.origins, vec!["https://example.com."]);
        assert_eq!(provider.read_count(), 4);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn ready_prompt_shows_aliases_without_provider_metadata() {
        let (directory, lockbox, _) = test_lockbox();
        let prompt = ready_prompt(Some(&lockbox), &CredentialScope::All);
        assert!(prompt.contains("`example-login`:"));
        assert!(prompt.contains("https://example.com"));
        assert!(prompt.contains("https://accounts.example.com"));
        assert!(!prompt.contains("password-ref"));
        assert!(!prompt.contains("onepassword"));
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn compatibility_runtime_has_no_tools_or_shutdown_owner() {
        let runtime = CharlotteNoop;
        assert!(runtime.tool_registrations().is_empty());
    }

    #[tokio::test]
    #[ignore = "requires the Playwright Chromium installation and a display"]
    async fn headed_activation_opens_exactly_one_context() {
        let browser = BrowserConfig {
            headless: false,
            ..BrowserConfig::default()
        };
        let Ok(host) = BrowserHost::start(BrowserHostConfig {
            backend: BrowserBackendKind::Playwright,
            browser: browser.clone(),
            cdp_endpoint: None,
        })
        .await
        else {
            panic!("start headed browser host");
        };
        let Ok(http) = HttpClient::new(ClientConfig::default()) else {
            panic!("build HTTP client");
        };
        let attempts = Arc::new(AtomicUsize::new(0));
        let backend = Arc::new(CountingBackend {
            inner: BrowserCharlotteBackend {
                host: host.clone(),
                browser,
                search: SearchConfig::default(),
                limits: CharlotteToolLimits::default(),
                http,
                runtime_context: Arc::new(NoLlmRuntime),
            },
            attempts: Arc::clone(&attempts),
        });
        let activation = Arc::new(CharlotteActivation::new(backend));

        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        let (first, second) = tokio::join!(activation.activate(), activation.activate());
        assert!(first.is_ok());
        assert!(second.is_ok());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        activation.close().await;
        assert!(host.close().await.is_ok());
    }
}
