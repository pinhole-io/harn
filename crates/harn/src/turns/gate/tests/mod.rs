#[cfg(feature = "charlotte")]
use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};

use std::sync::Mutex as StdMutex;

use harn_protocol::v1::AgentEventEnvelope;
use harn_protocol::{FrameDecoder, decode_message};

use super::*;
use crate::server::log::EventLog;
use crate::turns::plugin::{PluginSpec, PluginTool, TurnError, TurnPlugin};

mod tool_tests;

fn test_bus() -> Arc<ToolBus> {
    Arc::new(ToolBus::new(
        Arc::new(Mutex::new(EventLog::new())),
        String::new(),
    ))
}

#[cfg(feature = "charlotte")]
fn test_credential_lockbox() -> (
    std::path::PathBuf,
    lockbox::Lockbox,
    lockbox::MemoryProvider,
) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    let directory = std::env::temp_dir().join(format!(
        "harn-gate-lockbox-test-{}-{}",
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
origins = ["https://example.com"]
[profile.fields]
password = "password-ref"
"#,
        )
        .is_ok()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).is_ok());
    }
    let provider = lockbox::MemoryProvider::new();
    provider.insert("password-ref", "marker-password");
    let mut providers = lockbox::ProviderRegistry::new();
    assert!(providers.register(Arc::new(provider.clone())).is_ok());
    let Ok(lockbox) = lockbox::Lockbox::load(&path, providers) else {
        panic!("load test lockbox");
    };
    (directory, lockbox, provider)
}

struct HitTool {
    hits: Arc<AtomicUsize>,
}

#[cfg(feature = "charlotte")]
struct LockboxTool {
    lockbox: lockbox::Lockbox,
}

#[async_trait::async_trait]
impl Tool for HitTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("ping", serde_json::json!({"type": "object"}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::json!({"ok": true}))
    }
}

#[cfg(feature = "charlotte")]
#[async_trait::async_trait]
impl Tool for LockboxTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("credential_probe", serde_json::json!({"type": "object"}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        let resolved = self
            .lockbox
            .resolve("example-login", "https://example.com/login")
            .await
            .map_err(|_| ToolInvokeError::handler("credential unavailable", None))?;
        Ok(serde_json::json!({"fields": resolved.fields.len()}))
    }
}

struct Counting {
    hits: Arc<AtomicUsize>,
}

impl TurnPlugin for Counting {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("counting")
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(HitTool {
            hits: Arc::clone(&self.hits),
        })]
    }
}

struct Deny;

impl TurnPlugin for Deny {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("deny")
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), TurnError>> + Send + 'a>> {
        Box::pin(async move {
            if let Hook::BeforeTool(_) = hook {
                return Err(TurnError {
                    message: "plugin failed",
                });
            }
            Ok(())
        })
    }
}

struct AlsoRead;

impl TurnPlugin for AlsoRead {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("also-read")
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(NamedRead)]
    }
}

struct NamedRead;

#[async_trait::async_trait]
impl Tool for NamedRead {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("read", serde_json::json!({"type": "object"}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        Ok(serde_json::json!({"ok": true}))
    }
}

#[tokio::test]
async fn before_tool_deny_skips_the_tool() {
    let hits = Arc::new(AtomicUsize::new(0));
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Deny),
        Arc::new(Counting {
            hits: Arc::clone(&hits),
        }),
    ];
    let registry = match registry_from(&plugins, test_bus()).await {
        Ok(registry) => registry,
        Err(err) => panic!("registry: {}", err.message),
    };
    let result = registry.invoke("ping", serde_json::json!({})).await;
    let Err(err) = result else {
        panic!("deny did not fail the tool");
    };
    match err {
        ToolInvokeError::HandlerFailed { message, code } => {
            assert_eq!(message, "plugin failed");
            assert_eq!(code.as_deref(), Some("plugin"));
        }
        other => panic!("unexpected tool error: {other}"),
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn default_hook_runs_the_tool() {
    let hits = Arc::new(AtomicUsize::new(0));
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![Arc::new(Counting {
        hits: Arc::clone(&hits),
    })];
    let registry = match registry_from(&plugins, test_bus()).await {
        Ok(registry) => registry,
        Err(err) => panic!("registry: {}", err.message),
    };
    match registry.invoke("ping", serde_json::json!({})).await {
        Ok(_) => {}
        Err(err) => panic!("invoke: {err}"),
    }
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

struct FailTool;

#[async_trait::async_trait]
impl Tool for FailTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("fail", serde_json::json!({"type": "object"}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        Ok(serde_json::json!({"ok": false, "error": "not found"}))
    }
}

struct Failing;

impl TurnPlugin for Failing {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("failing")
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(FailTool)]
    }
}

#[test]
fn tool_failure_reads_the_short_error() {
    let failed = serde_json::json!({"ok": false, "error": "not found"});
    assert_eq!(tool_failure(&failed).as_deref(), Some("not found"));
    let ok = serde_json::json!({"ok": true, "stdout": "hello"});
    assert!(tool_failure(&ok).is_none());
    let bare = serde_json::json!({"ok": false});
    assert_eq!(tool_failure(&bare).as_deref(), Some("unknown error"));
}

#[test]
fn fetch_arguments_redact_url_credentials_and_query() {
    let arguments =
        serde_json::json!({"url": "https://user:password@example.com/path?token=secret"});
    assert_eq!(
        argument_json("fetch", &arguments, None),
        r#"{"url":"https://example.com/path"}"#
    );
}

#[test]
fn shell_command_stays_visible() {
    let arguments = serde_json::json!({"command": "git status"});
    assert_eq!(
        argument_json("shell", &arguments, None),
        r#"{"command":"git status"}"#
    );
}

#[test]
fn shell_command_redacts_env_values_and_pii() {
    let arguments = serde_json::json!({
        "command": "export API_KEY=supersecret curl https://example.com ada@example.com"
    });
    let logged = argument_json("shell", &arguments, None);
    assert!(logged.contains("curl"));
    assert!(logged.contains("https://example.com"));
    assert!(!logged.contains("supersecret"));
    assert!(!logged.contains("ada@example.com"));
    assert!(logged.contains("[REDACTED]"));
}

#[test]
fn ask_user_arguments_keep_the_question() {
    let arguments = serde_json::json!({
        "kind": "select",
        "prompt": "Pick a color",
        "options": [{"value": "green", "label": "Green"}]
    });
    let logged = argument_json("ask_user", &arguments, None);
    assert!(logged.contains("Pick a color"), "{logged}");
    assert!(!logged.contains("[REDACTED]"), "{logged}");
}

#[test]
fn dispatcher_arguments_redact_the_prompt() {
    let arguments = serde_json::json!({
        "id": "review",
        "prompt": "private request",
        "wake_at_ms": 1_760_000_000_000_u64
    });
    assert_eq!(
        argument_json("dispatch", &arguments, None),
        r#"{"id":"review","prompt":"[REDACTED]","wake_at_ms":1760000000000}"#
    );
}

struct SkipPolicy;

impl TurnPlugin for SkipPolicy {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("skip-policy")
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        let mut registration = PluginTool::new(Arc::new(FailTool));
        registration.retry_policy = superglue::tools::ToolRetryPolicy {
            on_error: superglue::tools::OnToolError::Skip,
        };
        vec![registration]
    }
}

type Note = (String, ToolPoint, bool, String, String);

struct Seen {
    notes: Arc<StdMutex<Vec<Note>>>,
}

impl TurnPlugin for Seen {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("seen")
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(FailTool)]
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), TurnError>> + Send + 'a>> {
        let notes = Arc::clone(&self.notes);
        Box::pin(async move {
            if let Hook::Tool(notice) = hook
                && let Ok(mut saved) = notes.lock()
            {
                saved.push((
                    notice.name.to_string(),
                    notice.point,
                    notice.ok,
                    notice.error.to_string(),
                    notice.arguments.to_string(),
                ));
            }
            Ok(())
        })
    }
}

struct NamedHitTool {
    name: &'static str,
    hits: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Tool for NamedHitTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(self.name, serde_json::json!({"type": "object"}))
            .with_description("named hit tool")
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::json!({"ok": true}))
    }
}
