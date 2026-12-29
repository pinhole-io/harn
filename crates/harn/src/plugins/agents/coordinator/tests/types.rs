use super::*;

pub(super) struct ToolThenFailCompleter;

impl crate::turns::Completer for ToolThenFailCompleter {
    fn complete<'a>(
        &'a self,
        request: crate::turns::CompletionRequest<'a>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<crate::turns::ModelReply, crate::turns::CompleterError>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let _ = request.tools.invoke("probe", serde_json::json!({})).await;
            let _ = request
                .tools
                .invoke("blocked_probe", serde_json::json!({}))
                .await;
            Err(crate::turns::CompleterError::Failed(
                "provider crashed".to_string(),
            ))
        })
    }
}

pub(super) struct ProbeTool {
    pub(super) name: &'static str,
}

#[async_trait::async_trait]
impl superglue::tools::Tool for ProbeTool {
    fn spec(&self) -> superglue::tools::ToolSpec {
        superglue::tools::ToolSpec::new(self.name, serde_json::json!({"type": "object"}))
            .with_description("probe")
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, superglue::tools::ToolInvokeError> {
        Ok(serde_json::json!({"ok": true}))
    }
}

pub(super) struct ProbePlugin;

impl crate::turns::TurnPlugin for ProbePlugin {
    fn spec(&self) -> crate::turns::PluginSpec {
        crate::turns::PluginSpec {
            id: "probe",
            description: "test probe tools",
            settings: &[],
        }
    }

    fn tools(&self) -> Vec<Arc<dyn superglue::tools::Tool>> {
        vec![
            Arc::new(ProbeTool { name: "probe" }),
            Arc::new(ProbeTool {
                name: "blocked_probe",
            }),
        ]
    }
}
