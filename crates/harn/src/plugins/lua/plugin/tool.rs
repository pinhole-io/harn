use super::*;

impl Inner {
    pub(super) async fn ensure(self: &Arc<Self>) -> Result<(), &'static str> {
        if self.started.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let dirs = self.lua_dirs();
        if !dirs.iter().any(|dir| harn_lua::has_sources(dir)) {
            return Ok(());
        }
        let opened = match tokio::task::spawn_blocking(move || Runtime::open_dirs(dirs)).await {
            Ok(opened) => opened,
            Err(_) => {
                self.started.store(false, Ordering::Release);
                return Err("lua config is invalid");
            }
        };
        let runtime = match opened {
            Ok(runtime) => runtime,
            Err(error) => {
                tracing::warn!(
                    error = %crate::fault::sanitize(&error.to_string()),
                    "lua config failed"
                );
                self.started.store(false, Ordering::Release);
                return Err("lua config is invalid");
            }
        };
        if let Ok(permissions) = runtime.permissions() {
            *self
                .permissions
                .write()
                .unwrap_or_else(|poison| poison.into_inner()) = permissions;
        }
        if let Ok(policy) = runtime.policy() {
            *self
                .policy
                .write()
                .unwrap_or_else(|poison| poison.into_inner()) = policy;
        }
        let runtime = Arc::new(runtime);
        *self
            .runtime
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(Arc::clone(&runtime));
        self.spawn_loop(runtime);
        Ok(())
    }

    pub(super) fn lua_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        match &self.dir {
            Some(dir) => dirs.push(dir.clone()),
            None if !self.packages.is_empty() => dirs.push(PathBuf::new()),
            None => {}
        }
        dirs.extend(self.packages.iter().cloned());
        dirs
    }

    pub(super) fn runtime(&self) -> Option<Arc<Runtime>> {
        self.runtime
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    pub(super) async fn reload(&self) {
        let Some(runtime) = self.runtime() else {
            return;
        };
        let permissions = Arc::clone(&self.permissions);
        let policy = Arc::clone(&self.policy);
        let reloaded = tokio::task::spawn_blocking(move || {
            let outcome = runtime.reload_if_changed()?;
            let next = match outcome {
                harn_lua::Reload::Failed(_) => None,
                harn_lua::Reload::Same | harn_lua::Reload::Applied => {
                    Some((runtime.permissions()?, runtime.policy()?))
                }
            };
            Ok::<_, harn_lua::LuaError>((outcome, next))
        })
        .await;
        let Ok(Ok((outcome, next))) = reloaded else {
            tracing::warn!("lua reload failed");
            return;
        };
        if let harn_lua::Reload::Failed(message) = outcome {
            tracing::warn!(
                error = %crate::fault::sanitize(&message),
                "lua reload kept the previous files"
            );
            return;
        }
        if let Some((next_permissions, next_policy)) = next {
            *permissions
                .write()
                .unwrap_or_else(|poison| poison.into_inner()) = next_permissions;
            *policy.write().unwrap_or_else(|poison| poison.into_inner()) = next_policy;
        }
    }

    pub(super) fn suppressed(&self, conversation_id: &str) -> bool {
        !conversation_id.is_empty() && self.dispatcher.lua_conversation(conversation_id)
    }

    pub(super) async fn fire_event(&self, conversation_id: &str, event: &str) {
        if self.suppressed(conversation_id) {
            return;
        }
        let Some(runtime) = self.runtime() else {
            return;
        };
        let specs = match runtime.automations() {
            Ok(specs) => specs,
            Err(error) => {
                tracing::warn!(
                    error = %crate::fault::sanitize(&error.to_string()),
                    "lua automations failed"
                );
                return;
            }
        };
        for spec in specs {
            let When::Event(name) = &spec.when else {
                continue;
            };
            if name != event || !self.take_rate(&spec.name, spec.rate_secs) {
                continue;
            }
            self.fire_and_dispatch(Arc::clone(&runtime), &spec, event)
                .await;
        }
    }

    pub(super) async fn fire_and_dispatch(
        &self,
        runtime: Arc<Runtime>,
        spec: &AutomationSpec,
        event: &str,
    ) {
        let name = spec.name.clone();
        let event_name = event.to_string();
        let report =
            tokio::task::spawn_blocking(move || runtime.fire_automation(&name, &event_name)).await;
        let prompt = match report {
            Ok(Ok(report)) => report.prompt,
            Ok(Err(error)) => {
                tracing::warn!(
                    error = %crate::fault::sanitize(&error.to_string()),
                    "lua automation failed"
                );
                return;
            }
            Err(_) => return,
        };
        if prompt.is_empty() {
            return;
        }
        self.dispatch(&spec.name, &prompt).await;
    }

    pub(super) async fn dispatch(&self, name: &str, prompt: &str) {
        let request = lua_request(name, prompt);
        if let Err(error) = self.dispatcher.dispatch(request).await {
            tracing::warn!(error = error.message(), "lua dispatch failed");
        }
    }

    pub(super) fn take_rate(&self, name: &str, rate_secs: u64) -> bool {
        let mut rates = self
            .rates
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let now = SystemTime::now();
        if !rate_open(rates.get(name).copied(), rate_secs, now) {
            return false;
        }
        rates.insert(name.to_string(), now);
        true
    }

    pub(super) fn spawn_loop(self: &Arc<Self>, runtime: Arc<Runtime>) {
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            let mut clocks = Vec::new();
            loop {
                tokio::select! {
                    () = inner.cancel.cancelled() => return,
                    () = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                }
                let specs = match runtime.automations() {
                    Ok(specs) => specs,
                    Err(_) => continue,
                };
                sync_clocks(&mut clocks, &specs);
                let now = SystemTime::now();
                for clock in &mut clocks {
                    let Some(due) = clock.next else {
                        continue;
                    };
                    if due > now {
                        continue;
                    }
                    if rate_open(clock.last, clock.rate_secs, now) {
                        clock.last = Some(now);
                        let task = Arc::clone(&runtime);
                        let name = clock.name.clone();
                        let report =
                            tokio::task::spawn_blocking(move || task.fire_automation(&name, ""))
                                .await;
                        if let Ok(Ok(report)) = report
                            && !report.prompt.is_empty()
                        {
                            inner.dispatch(&clock.name, &report.prompt).await;
                        }
                    }
                    clock.next = following(&clock.schedule, clock.start, now);
                }
            }
        });
    }
}

pub(super) async fn before_tool(
    inner: &Inner,
    session: &str,
    request: &crate::turns::ToolRequest<'_>,
) -> Result<(), TurnError> {
    let Some(runtime) = inner.runtime() else {
        return Ok(());
    };
    let tool = request.name.to_string();
    let resource = tool_resource(request.name, request.arguments);
    let session_owned = session.to_string();
    let effect = match tokio::task::spawn_blocking(move || {
        runtime.before_tool(&session_owned, &tool, &resource)
    })
    .await
    {
        Ok(Ok(effect)) => effect,
        Ok(Err(_)) | Err(_) => {
            return Err(TurnError {
                message: "lua hook rejected the tool",
            });
        }
    };
    log_notes(&effect.notes);
    if effect.aborted.is_some() {
        return Err(TurnError {
            message: "lua hook rejected the tool",
        });
    }
    if effect.denied {
        return Err(TurnError {
            message: "lua hook rejected the tool",
        });
    }
    Ok(())
}

pub(super) async fn observe_tool(
    inner: &Inner,
    session: &str,
    notice: &crate::turns::ToolNotice<'_>,
) -> Result<(), TurnError> {
    let Some(runtime) = inner.runtime() else {
        return Ok(());
    };
    let kind = match notice.point {
        ToolPoint::Call => "call",
        ToolPoint::Result => "result",
        ToolPoint::Blocked => "blocked",
    };
    let tool = notice.name.to_string();
    let resource = tool_resource(notice.name, notice.arguments);
    let kind_owned = kind.to_string();
    let session_owned = session.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        runtime.observe_tool(&session_owned, &kind_owned, &tool, &resource)
    })
    .await;
    if notice.point == ToolPoint::Blocked {
        inner.fire_event(session, "tool.blocked").await;
    }
    Ok(())
}

pub(super) async fn after_model(
    inner: &Inner,
    session: &str,
    done: &crate::turns::TurnDone,
) -> Result<(), TurnError> {
    let Some(runtime) = inner.runtime() else {
        return Ok(());
    };
    let user = done.user_text.to_string();
    let assistant = done.assistant_text.to_string();
    let session_owned = session.to_string();
    let effect = match tokio::task::spawn_blocking(move || {
        runtime.finish_turn(&session_owned, &user, &assistant)
    })
    .await
    {
        Ok(Ok(effect)) => effect,
        _ => {
            return Err(TurnError {
                message: "lua hook rejected the turn",
            });
        }
    };
    log_notes(&effect.notes);
    if effect.aborted.is_some() {
        inner.fire_event(session, "turn.failed").await;
        return Err(TurnError {
            message: "lua hook rejected the turn",
        });
    }
    inner.fire_event(session, "turn.completed").await;
    Ok(())
}

pub(super) fn log_notes(notes: &[harn_lua::HookNote]) {
    for note in notes {
        tracing::warn!(
            error = %crate::fault::sanitize(&note.message),
            "lua hook failed open"
        );
    }
}

pub(super) fn tool_resource(tool: &str, arguments: &serde_json::Value) -> String {
    if let Some(path) = arguments.get("path").and_then(serde_json::Value::as_str) {
        return bound(path);
    }
    if matches!(tool, "shell" | "process_start" | "process_restart")
        && let Some(command) = arguments.get("command").and_then(serde_json::Value::as_str)
    {
        return bound(&format!("command://{command}"));
    }
    if tool == "fetch"
        && let Some(url) = arguments.get("url").and_then(serde_json::Value::as_str)
    {
        return bound(url);
    }
    "tool://default".to_string()
}

pub(super) fn bound(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_control())
        .take(512)
        .collect()
}
