use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::prompting::PromptBuilder;
use lockbox::{MemoryProvider, ProviderRegistry};

use super::*;

mod charlotte_tests;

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
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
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
