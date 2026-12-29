use super::activation::activation_failed;
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum ActivationStatus {
    Disabled = 0,
    Starting = 1,
    Ready = 2,
    Disabling = 3,
    Closed = 4,
}

impl ActivationStatus {
    pub(super) fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Starting,
            2 => Self::Ready,
            3 => Self::Disabling,
            4 => Self::Closed,
            _ => Self::Disabled,
        }
    }
}

pub(super) enum ActivationLifecycle {
    Disabled,
    Starting,
    Ready(Arc<dyn ActiveCharlotteTools>),
    Disabling,
    Closed,
}

pub(super) struct ReadyCharlotteTools {
    pub(super) tool_set: CharlotteToolSet,
    pub(super) tools: BTreeMap<String, RegisteredCharlotteTool>,
}

#[async_trait::async_trait]
pub(super) trait ActiveCharlotteTools: Send + Sync {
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
pub(super) trait CharlotteActivationBackend: Send + Sync {
    async fn initialize(&self) -> Result<Arc<dyn ActiveCharlotteTools>, ToolInvokeError>;

    /// Public-web search that does not open the headed browser.
    async fn web_search(&self, arguments: Value) -> Result<Value, ToolInvokeError>;

    /// Public-web fetch that does not open the headed browser.
    async fn fetch(&self, arguments: Value) -> Result<Value, ToolInvokeError>;
}

pub(super) struct BrowserCharlotteBackend {
    pub(super) host: BrowserHost,
    pub(super) browser: BrowserConfig,
    pub(super) search: SearchConfig,
    pub(super) limits: CharlotteToolLimits,
    pub(super) http: HttpClient,
    pub(super) runtime_context: Arc<dyn ToolRuntimeContext>,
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

pub(super) enum ActivationStart {
    Ready(Arc<dyn ActiveCharlotteTools>),
    Failed,
    TimedOut,
}

pub(super) struct CharlotteDelegateTool {
    pub(super) name: String,
    pub(super) spec: ToolSpec,
    pub(super) activation: Arc<CharlotteActivation>,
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

pub(super) struct HarnToolRuntimeContext {
    pub(super) state: Arc<RuntimeToolState>,
    pub(super) http: HttpClient,
    pub(super) hooks: Arc<HookRegistry>,
    pub(super) guardrails: Arc<GuardrailRegistry>,
    pub(super) lockbox: Option<Arc<Lockbox>>,
}

impl HarnToolRuntimeContext {
    pub(super) fn new(
        state: Arc<RuntimeToolState>,
        http: HttpClient,
        lockbox: Option<Arc<Lockbox>>,
    ) -> Self {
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
