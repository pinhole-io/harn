use super::types::ActivationStart;
use super::*;

pub(super) const INITIALIZATION_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) const FAULT_NONE: u8 = 0;

pub(super) const FAULT_FAILED: u8 = 1;

pub(super) const FAULT_TIMED_OUT: u8 = 2;

impl CharlotteActivation {
    pub(super) fn new(backend: Arc<dyn CharlotteActivationBackend>) -> Self {
        Self::with_timeout(backend, INITIALIZATION_TIMEOUT)
    }

    pub(super) fn with_timeout(
        backend: Arc<dyn CharlotteActivationBackend>,
        timeout: Duration,
    ) -> Self {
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

    pub(super) fn status(&self) -> ActivationStatus {
        ActivationStatus::from_u8(self.status.load(Ordering::Acquire))
    }

    pub(super) async fn activate(self: &Arc<Self>) -> Result<Value, ToolInvokeError> {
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

    pub(super) fn failure_error(&self) -> ToolInvokeError {
        if self.failure.load(Ordering::Acquire) == FAULT_TIMED_OUT {
            activation_timed_out()
        } else {
            activation_failed()
        }
    }

    pub(super) async fn run_activation(self: Arc<Self>) {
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

    pub(super) async fn web_search(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        self.backend.web_search(arguments).await
    }

    pub(super) async fn fetch(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        self.backend.fetch(arguments).await
    }

    pub(super) async fn call(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<Value, ToolInvokeError> {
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

    pub(super) async fn disable(&self) {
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

    pub(super) async fn close(&self) {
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

    pub(super) fn signal_change(&self) {
        self.changes
            .send_modify(|version| *version = version.wrapping_add(1));
    }
}

pub(super) fn charlotte_registration(tool: Arc<dyn Tool>) -> PluginTool {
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

pub(super) fn activation_result() -> Value {
    json!({
        "ok": true,
        "status": "ready",
        "available_tools": ["web_search", "agentic_crawl"],
        "message": "The headed browser is ready."
    })
}

pub(super) fn activation_failed() -> ToolInvokeError {
    ToolInvokeError::handler(
        "headed browser activation failed",
        Some("browser_activation_failed".to_string()),
    )
}

pub(super) fn activation_timed_out() -> ToolInvokeError {
    ToolInvokeError::handler(
        "headed browser activation timed out",
        Some("browser_activation_timed_out".to_string()),
    )
}

pub(super) fn activation_closed() -> ToolInvokeError {
    ToolInvokeError::handler(
        "headed browser runtime is closed",
        Some("browser_runtime_closed".to_string()),
    )
}

pub(super) fn text_setting<'a>(
    settings: &'a BTreeMap<String, ResolvedPluginSetting>,
    key: &str,
) -> Result<&'a str, String> {
    match settings.get(key).map(|setting| &setting.value) {
        Some(PluginSettingValue::Text(value)) => Ok(value),
        _ => Err(format!("Charlotte setting {key} is invalid")),
    }
}

pub(super) fn env_setting(name: &str, max_bytes: usize) -> Result<Option<String>, String> {
    bounded_environment(name, max_bytes)
        .map_err(|_| format!("Charlotte environment setting {name} is invalid"))
}

pub(super) fn bool_setting(
    settings: &BTreeMap<String, ResolvedPluginSetting>,
    key: &str,
) -> Result<bool, String> {
    match settings.get(key).map(|setting| &setting.value) {
        Some(PluginSettingValue::Boolean(value)) => Ok(*value),
        _ => Err(format!("Charlotte setting {key} is invalid")),
    }
}

pub(super) fn integer_setting(
    settings: &BTreeMap<String, ResolvedPluginSetting>,
    key: &str,
) -> Result<i64, String> {
    match settings.get(key).map(|setting| &setting.value) {
        Some(PluginSettingValue::Integer(value)) => Ok(*value),
        _ => Err(format!("Charlotte setting {key} is invalid")),
    }
}
