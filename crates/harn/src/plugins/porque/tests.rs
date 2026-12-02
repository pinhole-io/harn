use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use uuid::Uuid;

use super::plugin::{
    Porque, PorqueFuture, PorqueTurns, PorqueTurnsError, PreparedTurn, bounded_prompt,
    external_agent_overrides, porque_session_id,
};
use crate::prompting::{PromptBuilder, PromptContext, PromptSlots};
use crate::turns::{
    Hook, PluginRegistry, PluginSettingValue, PluginSettings, TurnDone, TurnPlugin,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct PersistedTurn {
    session_id: Uuid,
    input: String,
    response: String,
    context_marker: u64,
}

#[derive(Default)]
struct MockPorqueTurns {
    prepare_fails: AtomicBool,
    persist_fails: AtomicBool,
    signal_fails: AtomicBool,
    ensure_count: AtomicUsize,
    prepare_count: AtomicUsize,
    persisted: Mutex<Vec<PersistedTurn>>,
    prepared_inputs: Mutex<Vec<String>>,
    signals: Mutex<Vec<(Uuid, Option<Uuid>, String)>>,
    signal_ready: tokio::sync::Notify,
}

impl MockPorqueTurns {
    fn persisted(&self) -> Vec<PersistedTurn> {
        match self.persisted.lock() {
            Ok(turns) => turns.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }
}

impl PorqueTurns for MockPorqueTurns {
    fn ensure_session<'a>(
        &'a self,
        _session_id: Uuid,
        _harn_conversation_id: &'a str,
    ) -> PorqueFuture<'a, ()> {
        Box::pin(async move {
            self.ensure_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
    }

    fn prepare<'a>(&'a self, _session_id: Uuid, input: &'a str) -> PorqueFuture<'a, PreparedTurn> {
        let input = input.to_string();
        Box::pin(async move {
            self.prepare_count.fetch_add(1, Ordering::Relaxed);
            match self.prepared_inputs.lock() {
                Ok(mut inputs) => inputs.push(input),
                Err(poisoned) => poisoned.into_inner().push(input),
            }
            if self.prepare_fails.load(Ordering::Relaxed) {
                return Err(PorqueTurnsError("prepare failed".to_string()));
            }
            Ok(PreparedTurn {
                dynamic_prompt_md: "remembered preference".to_string(),
                context: Arc::new(41_u64),
            })
        })
    }

    fn persist<'a>(
        &'a self,
        session_id: Uuid,
        input: &'a str,
        response: &'a str,
        prepared: &'a PreparedTurn,
    ) -> PorqueFuture<'a, Uuid> {
        Box::pin(async move {
            if self.persist_fails.load(Ordering::Relaxed) {
                return Err(PorqueTurnsError("persist failed".to_string()));
            }
            let Some(context_marker) = prepared.context.downcast_ref::<u64>() else {
                return Err(PorqueTurnsError("context type changed".to_string()));
            };
            let persisted = PersistedTurn {
                session_id,
                input: input.to_string(),
                response: response.to_string(),
                context_marker: *context_marker,
            };
            match self.persisted.lock() {
                Ok(mut turns) => turns.push(persisted),
                Err(poisoned) => poisoned.into_inner().push(persisted),
            }
            Ok(Uuid::from_u128(42))
        })
    }

    fn record_signal<'a>(
        &'a self,
        session_id: Uuid,
        turn_id: Option<Uuid>,
        event: &'a crate::turns::InteractionEvent,
    ) -> PorqueFuture<'a, ()> {
        Box::pin(async move {
            if self.signal_fails.load(Ordering::Relaxed) {
                return Err(PorqueTurnsError("signal failed".to_string()));
            }
            let label = format!("{event:?}");
            let row = (session_id, turn_id, label);
            match self.signals.lock() {
                Ok(mut signals) => signals.push(row),
                Err(poisoned) => poisoned.into_inner().push(row),
            }
            self.signal_ready.notify_waiters();
            Ok(())
        })
    }
}

fn runtime_plugin(turns: &Arc<MockPorqueTurns>) -> Arc<dyn TurnPlugin> {
    let plugin = Porque::with_turns(Arc::clone(turns) as Arc<dyn PorqueTurns>);
    match plugin.for_runtime("conversation-one") {
        Some(plugin) => plugin,
        None => panic!("configured porque plugin did not create runtime state"),
    }
}

#[test]
fn settings_expose_behavior_and_models_without_connections_or_authentication() {
    let plugin = Porque::new(None);
    let keys: Vec<&str> = plugin
        .settings()
        .iter()
        .map(|setting| setting.key)
        .collect();
    assert_eq!(
        keys,
        [
            "consolidation_enabled",
            "graphiti_ingest_enabled",
            "graphiti_max_facts",
            "graphiti_read_timeout_ms",
            "graphiti_ingest_timeout_ms",
            "openai_model",
            "embedding_model",
            "embedder_kind",
            "system_one_model",
        ]
    );
    assert!(
        keys.iter()
            .all(|key| !key.contains("url") && !key.contains("key") && !key.contains("database"))
    );
}

#[test]
fn gateway_model_is_converted_for_the_distillation_client() {
    let mut registry = PluginRegistry::new();
    if let Err(error) = registry.register(Arc::new(Porque::new(None))) {
        panic!("register porque: {}", error.message);
    }
    let mut file = PluginSettings::new();
    file.entry("porque".to_string()).or_default().insert(
        "openai_model".to_string(),
        PluginSettingValue::Text("openai:gpt-4o-mini".to_string()),
    );
    let resolved = match registry.resolve_settings(&file) {
        Ok(resolved) => resolved,
        Err(error) => panic!("resolve porque settings: {}", error.message),
    };
    let overrides = match external_agent_overrides(&resolved) {
        Ok(overrides) => overrides,
        Err(error) => panic!("convert porque settings: {error}"),
    };

    assert_eq!(overrides.openai_model, "gpt-4o-mini");
    assert_eq!(overrides.embedding_model, "openai:text-embedding-3-small");
    assert_eq!(overrides.system_one_model, "typesafe:jev-latest");

    let Some(settings) = file.get_mut("porque") else {
        panic!("porque file settings are missing");
    };
    settings.insert(
        "openai_model".to_string(),
        PluginSettingValue::Text("deepseek:deepseek-chat".to_string()),
    );
    let resolved = match registry.resolve_settings(&file) {
        Ok(resolved) => resolved,
        Err(error) => panic!("resolve deepseek settings: {}", error.message),
    };
    let overrides = match external_agent_overrides(&resolved) {
        Ok(overrides) => overrides,
        Err(error) => panic!("convert deepseek settings: {error}"),
    };
    assert_eq!(overrides.openai_model, "deepseek:deepseek-chat");

    let Some(settings) = file.get_mut("porque") else {
        panic!("porque file settings are missing");
    };
    settings.insert(
        "embedding_model".to_string(),
        PluginSettingValue::Text("text-embedding-3-small".to_string()),
    );
    let resolved = match registry.resolve_settings(&file) {
        Ok(resolved) => resolved,
        Err(error) => panic!("resolve providerless embedding settings: {}", error.message),
    };
    let overrides = match external_agent_overrides(&resolved) {
        Ok(overrides) => overrides,
        Err(error) => panic!("convert providerless embedding settings: {error}"),
    };
    assert_eq!(overrides.embedding_model, "openai:text-embedding-3-small");

    let Some(settings) = file.get_mut("porque") else {
        panic!("porque file settings are missing");
    };
    settings.insert(
        "embedding_model".to_string(),
        PluginSettingValue::Text("openai:embedding:text-embedding-3-small".to_string()),
    );
    assert!(registry.resolve_settings(&file).is_err());
}

#[tokio::test]
async fn injects_context_and_persists_the_matching_packet() {
    let turns = Arc::new(MockPorqueTurns::default());
    let plugin = runtime_plugin(&turns);
    let context = PromptContext {
        user_text: "hello",
        system_note: "",
        current_time: jiff::Timestamp::now(),
    };
    let mut slots = PromptSlots::new();

    match plugin.contribute_prompt(&context, &mut slots).await {
        Ok(()) => {}
        Err(error) => panic!("prompt contribution failed: {error}"),
    }
    let prompt = match PromptBuilder::new(context, slots).build() {
        Ok(prompt) => prompt,
        Err(error) => panic!("prompt build failed: {error}"),
    };
    assert!(
        prompt
            .volatile
            .iter()
            .any(|part| part == "remembered preference")
    );

    let mut done = TurnDone {
        user_text: "hello".to_string(),
        assistant_text: "welcome".to_string(),
    };
    match plugin.on(Hook::AfterModel(&mut done)).await {
        Ok(()) => {}
        Err(error) => panic!("after-model hook failed: {}", error.message),
    }

    assert_eq!(turns.ensure_count.load(Ordering::Relaxed), 1);
    assert_eq!(
        turns.persisted(),
        [PersistedTurn {
            session_id: porque_session_id("conversation-one"),
            input: "hello".to_string(),
            response: "welcome".to_string(),
            context_marker: 41,
        }]
    );
}

#[tokio::test]
async fn primed_prepare_is_reused_by_contribute_prompt() {
    let turns = Arc::new(MockPorqueTurns::default());
    let plugin = runtime_plugin(&turns);
    plugin.prime_prompt("hello");
    let context = PromptContext {
        user_text: "hello",
        system_note: "",
        current_time: jiff::Timestamp::now(),
    };
    let mut slots = PromptSlots::new();
    match plugin.contribute_prompt(&context, &mut slots).await {
        Ok(()) => {}
        Err(error) => panic!("prompt contribution failed: {error}"),
    }
    assert_eq!(turns.prepare_count.load(Ordering::Relaxed), 1);
    assert_eq!(turns.ensure_count.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn primed_prepare_rejects_a_stale_or_empty_prompt() {
    let turns = Arc::new(MockPorqueTurns::default());
    let plugin = runtime_plugin(&turns);
    plugin.prime_prompt("stale");
    plugin.prime_prompt("");
    let context = PromptContext {
        user_text: "fresh",
        system_note: "",
        current_time: jiff::Timestamp::now(),
    };
    let mut slots = PromptSlots::new();
    assert!(plugin.contribute_prompt(&context, &mut slots).await.is_ok());
    let inputs = match turns.prepared_inputs.lock() {
        Ok(inputs) => inputs.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    assert!(inputs.iter().any(|input| input == "fresh"));
    assert!(inputs.iter().all(|input| !input.is_empty()));
}

#[tokio::test]
async fn drop_aborts_a_primed_task() {
    let dropped = Arc::new(AtomicBool::new(false));
    let started = Arc::new(tokio::sync::Notify::new());
    let finished = Arc::new(tokio::sync::Notify::new());
    let turns = Arc::new(WaitingTurns {
        dropped: Arc::clone(&dropped),
        started: Arc::clone(&started),
        finished: Arc::clone(&finished),
    });
    let plugin = match Porque::with_turns(turns).for_runtime("conversation-one") {
        Some(plugin) => plugin,
        None => panic!("waiting porque runtime"),
    };
    let started_wait = started.notified();
    plugin.prime_prompt("hello");
    started_wait.await;
    drop(plugin);
    let aborted = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while !dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(aborted.is_ok());
}

struct FlagOnDrop {
    dropped: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}

impl Drop for FlagOnDrop {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

struct WaitingTurns {
    dropped: Arc<AtomicBool>,
    started: Arc<tokio::sync::Notify>,
    finished: Arc<tokio::sync::Notify>,
}

impl PorqueTurns for WaitingTurns {
    fn ensure_session<'a>(
        &'a self,
        _session_id: Uuid,
        _harn_conversation_id: &'a str,
    ) -> PorqueFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn prepare<'a>(&'a self, _session_id: Uuid, _input: &'a str) -> PorqueFuture<'a, PreparedTurn> {
        let dropped = Arc::clone(&self.dropped);
        let started = Arc::clone(&self.started);
        let finished = Arc::clone(&self.finished);
        Box::pin(async move {
            let _flag = FlagOnDrop {
                dropped,
                notify: finished,
            };
            started.notify_one();
            std::future::pending::<()>().await;
            Ok(PreparedTurn {
                dynamic_prompt_md: String::new(),
                context: Arc::new(0_u64),
            })
        })
    }

    fn persist<'a>(
        &'a self,
        _session_id: Uuid,
        _input: &'a str,
        _response: &'a str,
        _prepared: &'a PreparedTurn,
    ) -> PorqueFuture<'a, Uuid> {
        Box::pin(async { Ok(Uuid::nil()) })
    }

    fn record_signal<'a>(
        &'a self,
        _session_id: Uuid,
        _turn_id: Option<Uuid>,
        _event: &'a crate::turns::InteractionEvent,
    ) -> PorqueFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn retrieval_failure_does_not_fail_the_turn() {
    let turns = Arc::new(MockPorqueTurns::default());
    turns.prepare_fails.store(true, Ordering::Relaxed);
    let plugin = runtime_plugin(&turns);
    let context = PromptContext {
        user_text: "hello",
        system_note: "",
        current_time: jiff::Timestamp::now(),
    };
    let mut slots = PromptSlots::new();

    assert!(plugin.contribute_prompt(&context, &mut slots).await.is_ok());
    let mut done = TurnDone {
        user_text: "hello".to_string(),
        assistant_text: "welcome".to_string(),
    };
    assert!(plugin.on(Hook::AfterModel(&mut done)).await.is_ok());
    assert!(turns.persisted().is_empty());
}

#[tokio::test]
async fn persistence_failure_does_not_fail_the_turn() {
    let turns = Arc::new(MockPorqueTurns::default());
    turns.persist_fails.store(true, Ordering::Relaxed);
    let plugin = runtime_plugin(&turns);
    let context = PromptContext {
        user_text: "hello",
        system_note: "",
        current_time: jiff::Timestamp::now(),
    };
    let mut slots = PromptSlots::new();

    assert!(plugin.contribute_prompt(&context, &mut slots).await.is_ok());
    let mut done = TurnDone {
        user_text: "hello".to_string(),
        assistant_text: "welcome".to_string(),
    };
    assert!(plugin.on(Hook::AfterModel(&mut done)).await.is_ok());
}

#[tokio::test]
async fn session_is_ensured_once_for_each_runtime() {
    let turns = Arc::new(MockPorqueTurns::default());
    let plugin = runtime_plugin(&turns);
    for input in ["first", "second"] {
        let context = PromptContext {
            user_text: input,
            system_note: "",
            current_time: jiff::Timestamp::now(),
        };
        let mut slots = PromptSlots::new();
        assert!(plugin.contribute_prompt(&context, &mut slots).await.is_ok());
    }

    assert_eq!(turns.ensure_count.load(Ordering::Relaxed), 1);
}

#[test]
fn session_mapping_is_stable_and_conversation_specific() {
    assert_eq!(
        porque_session_id("conversation-one"),
        porque_session_id("conversation-one")
    );
    assert_ne!(
        porque_session_id("conversation-one"),
        porque_session_id("conversation-two")
    );
}

#[test]
fn prompt_bound_removes_nuls_without_splitting_utf8() {
    assert_eq!(bounded_prompt("a\0éz", 3), "aé");
}

#[tokio::test]
async fn interaction_hook_records_the_last_turn_without_failing_the_turn() {
    use crate::plugins::user_input::{ApprovalDecision, ApprovalScope};
    use crate::turns::InteractionEvent;

    let turns = Arc::new(MockPorqueTurns::default());
    let plugin = runtime_plugin(&turns);
    let context = PromptContext {
        user_text: "hello",
        system_note: "",
        current_time: jiff::Timestamp::now(),
    };
    let mut slots = PromptSlots::new();
    assert!(plugin.contribute_prompt(&context, &mut slots).await.is_ok());
    let mut done = TurnDone {
        user_text: "hello".to_string(),
        assistant_text: "welcome".to_string(),
    };
    assert!(plugin.on(Hook::AfterModel(&mut done)).await.is_ok());

    let event = InteractionEvent::ToolApproval {
        tool: "shell".into(),
        resources: vec!["command://redacted".into()],
        decision: ApprovalDecision::Deny,
        scope: ApprovalScope::Project,
    };
    assert!(plugin.on(Hook::Interaction(&event)).await.is_ok());
    let recorded = wait_for_signal(&turns).await;
    assert_eq!(recorded.0, porque_session_id("conversation-one"));
    assert_eq!(recorded.1, Some(Uuid::from_u128(42)));
    assert!(recorded.2.contains("command://redacted"));
    assert!(recorded.2.contains("shell"));

    turns.signal_fails.store(true, Ordering::Relaxed);
    assert!(plugin.on(Hook::Interaction(&event)).await.is_ok());
}

async fn wait_for_signal(turns: &MockPorqueTurns) -> (Uuid, Option<Uuid>, String) {
    for _ in 0..50 {
        if let Some(row) = turns
            .signals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .first()
            .cloned()
        {
            return row;
        }
        tokio::task::yield_now().await;
    }
    panic!("porque signal was not recorded");
}
