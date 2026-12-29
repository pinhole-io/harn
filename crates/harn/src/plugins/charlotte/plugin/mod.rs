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

mod activation;
mod types;

#[cfg(test)]
use activation::activation_failed;
use activation::{
    bool_setting, charlotte_registration, env_setting, integer_setting, text_setting,
};
#[cfg(test)]
use types::ActiveCharlotteTools;
use types::{
    ActivationLifecycle, ActivationStatus, BrowserCharlotteBackend, CharlotteActivationBackend,
    CharlotteDelegateTool, HarnToolRuntimeContext,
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
            parse_allowlist(text_setting(settings, "host_allowlist")?).map_err(str::to_string)?;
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
        let searxng_timeout =
            charlotte::search::searxng_request_timeout_from_env().map_err(|err| err.to_string())?;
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

struct CharlotteActivation {
    backend: Arc<dyn CharlotteActivationBackend>,
    lifecycle: Mutex<ActivationLifecycle>,
    status: AtomicU8,
    failure: AtomicU8,
    timeout: Duration,
    changes: watch::Sender<u64>,
}

#[cfg(test)]
mod tests;
