use super::*;

pub(super) struct Suffix;

impl TurnPlugin for Suffix {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("suffix")
    }

    fn contribute_prompt<'a>(
        &'a self,
        _context: &'a PromptContext<'_>,
        slots: &'a mut PromptSlots,
    ) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send + 'a>> {
        Box::pin(async move { slots.add(PromptSlot::StablePlugin, "RULE") })
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), TurnError>> + Send + 'a>> {
        Box::pin(async move {
            let _ = hook;
            Ok(())
        })
    }
}

pub(super) struct FailPlugin;

impl TurnPlugin for FailPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("fail")
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), TurnError>> + Send + 'a>> {
        Box::pin(async move {
            if let Hook::BeforeModel(_) = hook {
                return Err(TurnError {
                    message: "plugin failed",
                });
            }
            Ok(())
        })
    }
}

pub(super) struct Probe {
    pub(super) calls: Arc<AtomicUsize>,
    pub(super) last_tool_count: Arc<AtomicUsize>,
    pub(super) last_rounds: Arc<AtomicUsize>,
    pub(super) reply: String,
}

impl Completer for Probe {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            return Box::pin(async {
                Ok(ModelReply {
                    text: CHOOSER_FALLBACK.to_string(),
                    usage: None,
                })
            });
        }
        let calls = Arc::clone(&self.calls);
        let last_tool_count = Arc::clone(&self.last_tool_count);
        let last_rounds = Arc::clone(&self.last_rounds);
        let reply = self.reply.clone();
        let tools = request.tools;
        let rounds = request.max_tool_rounds;
        let lane = Arc::clone(&request.lane);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            last_tool_count.store(tools.list_specs().await.len(), Ordering::SeqCst);
            last_rounds.store(rounds as usize, Ordering::SeqCst);
            lane.push(StreamPiece::Text(reply.clone()));
            Ok(ModelReply {
                text: reply,
                usage: None,
            })
        })
    }
}

pub(super) struct ChooserProbe {
    pub(super) inner: Probe,
    pub(super) chooser_reply: String,
}

impl Completer for ChooserProbe {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            let reply = self.chooser_reply.clone();
            Box::pin(async move {
                Ok(ModelReply {
                    text: reply,
                    usage: None,
                })
            })
        } else {
            self.inner.complete(request)
        }
    }
}

pub(super) struct LookupWorkflowPlugin;

impl TurnPlugin for LookupWorkflowPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("lookup")
    }

    fn workflows(&self) -> Vec<super::super::WorkflowSpec> {
        vec![super::super::WorkflowSpec {
            id: "files".to_string(),
            description: "Look up files with read tools.".to_string(),
            lane: "tool_loop".to_string(),
            tools: vec!["ping".to_string()],
            task_type: super::super::TaskType::Lookup,
            verifier_id: "unchecked".to_string(),
            criteria: "the file was found".to_string(),
            prompt: "Prefer the read tools.".to_string(),
            max_rounds: 2,
            outline: Vec::new(),
        }]
    }
}

pub(super) struct MigrateWorkflowPlugin;

impl TurnPlugin for MigrateWorkflowPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("demo")
    }

    fn workflows(&self) -> Vec<super::super::WorkflowSpec> {
        vec![super::super::WorkflowSpec {
            id: "migrate".to_string(),
            description: "Multi-step migration.".to_string(),
            lane: "plan_execute".to_string(),
            tools: Vec::new(),
            task_type: super::super::TaskType::Config,
            verifier_id: "unchecked".to_string(),
            criteria: "config matches intent".to_string(),
            prompt: String::new(),
            max_rounds: 1,
            outline: vec![
                "read current config".to_string(),
                "write new config".to_string(),
                "validate config".to_string(),
            ],
        }]
    }
}

pub(super) struct NamedTool {
    pub(super) name: &'static str,
}

#[async_trait::async_trait]
impl superglue::tools::Tool for NamedTool {
    fn spec(&self) -> superglue::tools::ToolSpec {
        superglue::tools::ToolSpec::new(self.name, serde_json::json!({"type": "object"}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, superglue::tools::ToolInvokeError> {
        Ok(serde_json::json!({"ok": true}))
    }
}

pub(super) struct WorkspaceToolsPlugin;

impl TurnPlugin for WorkspaceToolsPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("workspace-tools")
    }

    fn tools(&self) -> Vec<Arc<dyn superglue::tools::Tool>> {
        vec![
            Arc::new(NamedTool { name: "read" }),
            Arc::new(NamedTool { name: "ls" }),
            Arc::new(NamedTool { name: "write" }),
            Arc::new(NamedTool { name: "web_search" }),
            Arc::new(NamedTool {
                name: "agentic_crawl",
            }),
        ]
    }
}

pub(super) struct AgentsToolPlugin;

impl TurnPlugin for AgentsToolPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("agents-fixture")
    }

    fn tools(&self) -> Vec<Arc<dyn superglue::tools::Tool>> {
        vec![Arc::new(NamedTool { name: "agents" })]
    }
}

pub(super) struct LaneProbe {
    pub(super) calls: Arc<AtomicUsize>,
    pub(super) last_names: Arc<Mutex<Vec<String>>>,
    pub(super) last_prompt: Arc<Mutex<String>>,
    pub(super) chooser_reply: String,
    pub(super) reply: String,
}

impl Completer for LaneProbe {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            let reply = self.chooser_reply.clone();
            return Box::pin(async move {
                Ok(ModelReply {
                    text: reply,
                    usage: None,
                })
            });
        }
        let calls = Arc::clone(&self.calls);
        let last_names = Arc::clone(&self.last_names);
        let last_prompt = Arc::clone(&self.last_prompt);
        let reply = self.reply.clone();
        let tools = request.tools;
        let prompt = request.prompt.joined();
        let lane = Arc::clone(&request.lane);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let mut names: Vec<String> = tools
                .list_specs()
                .await
                .into_iter()
                .map(|spec| spec.name)
                .collect();
            names.sort();
            *last_names.lock().await = names;
            *last_prompt.lock().await = prompt;
            lane.push(StreamPiece::Text(reply.clone()));
            Ok(ModelReply {
                text: reply,
                usage: None,
            })
        })
    }
}
