//! Wrap each plugin tool so `Hook::BeforeTool` can reject the call.

use std::sync::Arc;

use superglue::tools::{Tool, ToolInvokeError, ToolRegistry, ToolSpec};

use super::plugin::{Hook, PluginError, ToolRequest, TurnPlugin, run_hook};

/// Build one registry from `plugins`, in order.
///
/// A repeated tool name fails with the duplicate-plugin error.
pub(crate) async fn registry_from(
    plugins: &[Arc<dyn TurnPlugin>],
) -> Result<ToolRegistry, PluginError> {
    let registry = ToolRegistry::new();
    for plugin in plugins {
        for tool in plugin.tools() {
            let gated = Arc::new(GatedTool {
                inner: tool,
                plugins: plugins.to_vec(),
            });
            if registry.register(gated).await.is_err() {
                tracing::warn!("duplicate tool");
                return Err(PluginError::duplicate());
            }
        }
    }
    Ok(registry)
}

struct GatedTool {
    inner: Arc<dyn Tool>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
}

#[async_trait::async_trait]
impl Tool for GatedTool {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn context_policy(&self) -> superglue::tools::ToolContextPolicy {
        self.inner.context_policy()
    }

    async fn call(
        &self,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        let name = self.inner.spec().name;
        tracing::debug!(tool = %name, "tool call");
        let request = ToolRequest {
            name: &name,
            arguments: &arguments,
        };
        if let Err(err) = run_hook(&self.plugins, Hook::BeforeTool(&request)).await {
            return Err(ToolInvokeError::handler(
                err.message,
                Some("plugin".to_string()),
            ));
        }
        self.inner.call(arguments).await
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::turns::plugin::{TurnError, TurnPlugin};

    struct HitTool {
        hits: Arc<AtomicUsize>,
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

    struct Counting {
        hits: Arc<AtomicUsize>,
    }

    impl TurnPlugin for Counting {
        fn id(&self) -> &'static str {
            "counting"
        }

        fn tools(&self) -> Vec<Arc<dyn Tool>> {
            vec![Arc::new(HitTool {
                hits: Arc::clone(&self.hits),
            })]
        }
    }

    struct Deny;

    impl TurnPlugin for Deny {
        fn id(&self) -> &'static str {
            "deny"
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
        fn id(&self) -> &'static str {
            "also-read"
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
        let registry = match registry_from(&plugins).await {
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
        let registry = match registry_from(&plugins).await {
            Ok(registry) => registry,
            Err(err) => panic!("registry: {}", err.message),
        };
        match registry.invoke("ping", serde_json::json!({})).await {
            Ok(_) => {}
            Err(err) => panic!("invoke: {err}"),
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn duplicate_tool_name_fails() {
        let core = crate::tools_core::ToolsCore::new(std::path::PathBuf::from("."));
        let plugins: Vec<Arc<dyn TurnPlugin>> = vec![Arc::new(core), Arc::new(AlsoRead)];
        match registry_from(&plugins).await {
            Ok(_) => panic!("duplicate tool was accepted"),
            Err(err) => assert_eq!(err, PluginError::duplicate()),
        }
    }
}
