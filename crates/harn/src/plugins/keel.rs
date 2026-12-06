//! Harn host for the Keel SDK. The plugin maps turn hooks onto `Verifier`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use keel::{
    AgentId, ChildReturn, ChoiceCall, DecideError, Decider, Keel, PinnedContext, ProposedCall,
    ReasonCode, SessionId, SourceId, ToolResult, TurnClose, VerificationId, Verifier,
};
use tokio_util::sync::CancellationToken;

use crate::turns::{
    ChildReturnNotice, Completer, CompleterError, CompletionRequest, Hook, PieceLane, PluginSpec,
    PromptBlocks, RuntimePluginContext, StartedRuntime, ToolNotice, ToolPoint, ToolRequest,
    TurnDone, TurnError, TurnMessage, TurnPlugin, TurnRole,
};

pub(crate) const ID: &str = "keel";

const MAX_TURN_SOURCES: usize = 128;
const MAX_CHILD_RECEIPTS: usize = 256;
const REJECTED_TOOL: &str = "keel rejected the tool";
const UNAVAILABLE: &str = "keel is unavailable";
const NOT_CONFIGURED: &str = "keel is not configured";

type ChildReceipts = Arc<Mutex<Vec<(String, VerificationId)>>>;

enum State {
    Ready(Arc<dyn Verifier>),
    Idle,
    Broken,
}

/// In-process Keel. Tests pass a fake `Verifier`. Production builds `Keel`.
pub(crate) struct KeelPlugin {
    state: State,
    parent_id: String,
    sources: Mutex<Vec<SourceId>>,
    receipts: ChildReceipts,
    agents: Option<Arc<crate::plugins::agents::AgentCoordinator>>,
}

/// Closed-option decider on top of the Harn completer.
struct SuperGlueDecider {
    completer: Arc<dyn Completer>,
    model: String,
}

#[async_trait]
impl Decider for SuperGlueDecider {
    async fn choose(&self, call: &ChoiceCall) -> Result<keel::ChoiceAnswer, DecideError> {
        let prompt = PromptBlocks::cached_only(
            "Pick one option. Reply with JSON only: {\"option_id\":\"...\"}.",
        );
        let options = call
            .options
            .iter()
            .map(|option| format!("- {}: {}", option.id, option.label))
            .collect::<Vec<_>>()
            .join("\n");
        let user = format!("{}\n\nOptions:\n{options}\n\n{}", call.prompt, call.data);
        let messages = [TurnMessage {
            role: TurnRole::User,
            text: user,
            images: Vec::new(),
        }];
        let tools = superglue::tools::ToolRegistry::new();
        let lane = Arc::new(PieceLane::new());
        let steering = Arc::new(tokio::sync::Mutex::new(VecDeque::new()));
        let thinking = "none";
        let reply = self
            .completer
            .complete(CompletionRequest {
                prompt: &prompt,
                messages: &messages,
                tools: &tools,
                model: &self.model,
                thinking,
                max_tool_rounds: 0,
                cancel: CancellationToken::new(),
                lane,
                steering,
                answer_after_tool_cap: false,
            })
            .await
            .map_err(|_err: CompleterError| DecideError::Failed)?;
        let option_id = option_id(&reply.text).ok_or(DecideError::Failed)?;
        if !call.options.iter().any(|option| option.id == option_id) {
            return Err(DecideError::UnknownOption);
        }
        Ok(keel::ChoiceAnswer {
            option_id,
            confidence: 0.9,
            model_id: self.model.clone(),
            reasons: Vec::new(),
        })
    }
}

fn option_id(text: &str) -> Option<String> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(&text[start..=end]).ok()?;
    let id = value.get("option_id")?.as_str()?;
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

impl KeelPlugin {
    /// Metadata catalog instance. It does not open the store.
    pub(crate) fn idle() -> Self {
        Self {
            state: State::Idle,
            parent_id: String::new(),
            sources: Mutex::new(Vec::new()),
            receipts: Arc::new(Mutex::new(Vec::new())),
            agents: None,
        }
    }

    /// Open the store when `KEEL_DB` is set. A missing variable leaves the plugin idle.
    ///
    /// `KEEL_MODEL` unset or `scripted` uses the scripted decider.
    /// Any other model uses `completer`.
    pub(crate) fn from_environment_with(
        completer: Arc<dyn Completer>,
        agents: Option<Arc<crate::plugins::agents::AgentCoordinator>>,
    ) -> Self {
        let mut plugin = Self::open(completer);
        plugin.agents = agents;
        plugin
    }

    fn open(completer: Arc<dyn Completer>) -> Self {
        let Some(db) = std::env::var_os("KEEL_DB") else {
            tracing::info!("keel idle");
            return Self::idle();
        };
        let Some(policy) = std::env::var_os("KEEL_POLICY") else {
            tracing::warn!("keel is not configured");
            return Self::broken();
        };
        let model = std::env::var("KEEL_MODEL").unwrap_or_default();
        let model = if model.is_empty() {
            "scripted".to_string()
        } else {
            model
        };
        let opened = if model == "scripted" {
            open_keel(PathBuf::from(db), PathBuf::from(policy))
        } else {
            open_keel_with(
                PathBuf::from(db),
                PathBuf::from(policy),
                Arc::new(SuperGlueDecider {
                    completer,
                    model: model.clone(),
                }),
                &model,
            )
        };
        match opened {
            Ok(keel) => {
                tracing::info!("keel store open");
                Self {
                    state: State::Ready(Arc::new(keel)),
                    parent_id: String::new(),
                    sources: Mutex::new(Vec::new()),
                    receipts: Arc::new(Mutex::new(Vec::new())),
                    agents: None,
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "keel store failed");
                Self::broken()
            }
        }
    }

    fn broken() -> Self {
        Self {
            state: State::Broken,
            parent_id: String::new(),
            sources: Mutex::new(Vec::new()),
            receipts: Arc::new(Mutex::new(Vec::new())),
            agents: None,
        }
    }

    /// Test constructor. The verifier is already built.
    #[cfg(test)]
    fn ready(verifier: Arc<dyn Verifier>) -> Self {
        Self {
            state: State::Ready(verifier),
            parent_id: "sess".to_string(),
            sources: Mutex::new(Vec::new()),
            receipts: Arc::new(Mutex::new(Vec::new())),
            agents: None,
        }
    }

    #[cfg(test)]
    fn is_idle(&self) -> bool {
        matches!(self.state, State::Idle)
    }

    fn bound(&self, parent_id: &str) -> Arc<Self> {
        let state = match &self.state {
            State::Ready(verifier) => State::Ready(Arc::clone(verifier)),
            State::Idle => State::Idle,
            State::Broken => State::Broken,
        };
        Arc::new(Self {
            state,
            parent_id: parent_id.to_string(),
            sources: Mutex::new(Vec::new()),
            receipts: Arc::clone(&self.receipts),
            agents: self.agents.clone(),
        })
    }
}

impl TurnPlugin for KeelPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::new(ID, "Ground drafts and actions before they leave the turn.")
    }

    fn start_runtime<'a>(
        &'a self,
        context: &'a RuntimePluginContext,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<StartedRuntime, TurnError>> + Send + 'a>,
    > {
        Box::pin(async move {
            match self.state {
                State::Ready(_) => {
                    tracing::info!("keel attached");
                    Ok(StartedRuntime::Replace(self.bound(&context.parent_id)))
                }
                State::Idle => Ok(StartedRuntime::Skip),
                State::Broken => Err(TurnError {
                    message: NOT_CONFIGURED,
                }),
            }
        })
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), TurnError>> + Send + 'a>>
    {
        Box::pin(async move {
            let State::Ready(verifier) = &self.state else {
                return Err(TurnError {
                    message: NOT_CONFIGURED,
                });
            };
            match hook {
                Hook::BeforeTool(request) => note(
                    "tool",
                    before_tool(verifier.as_ref(), &self.parent_id, request).await,
                ),
                Hook::Tool(notice) => {
                    if notice.point != ToolPoint::Result {
                        return Ok(());
                    }
                    after_tool(
                        verifier.as_ref(),
                        &self.parent_id,
                        &self.sources,
                        &self.receipts,
                        self.agents.as_deref(),
                        notice,
                    )
                    .await
                }
                Hook::AfterModel(done) => {
                    before_finish(
                        verifier.as_ref(),
                        &self.parent_id,
                        &self.sources,
                        &self.receipts,
                        done,
                    )
                    .await
                }
                Hook::BeforeSubagentReturn(child) => {
                    before_return(verifier.as_ref(), &self.sources, &self.receipts, child).await
                }
                Hook::BeforeModel(_) | Hook::Interaction(_) => Ok(()),
            }
        })
    }
}

async fn before_tool(
    verifier: &dyn Verifier,
    parent: &str,
    request: &ToolRequest<'_>,
) -> Result<(), TurnError> {
    let (session_id, agent_id) = ids(parent)?;
    let draft = request
        .arguments
        .get("draft")
        .and_then(|value| serde_json::from_value(value.clone()).ok());
    let decision = verifier
        .before_tool(ProposedCall {
            tool: request.name.to_string(),
            arguments: request.arguments.clone(),
            session_id,
            agent_id,
            draft,
            pinned: PinnedContext::default(),
        })
        .await
        .map_err(|_| TurnError {
            message: UNAVAILABLE,
        })?;
    if decision.allowed {
        Ok(())
    } else {
        Err(TurnError {
            message: REJECTED_TOOL,
        })
    }
}

async fn after_tool(
    verifier: &dyn Verifier,
    parent: &str,
    sources: &Mutex<Vec<SourceId>>,
    receipts: &ChildReceipts,
    agents: Option<&crate::plugins::agents::AgentCoordinator>,
    notice: &ToolNotice<'_>,
) -> Result<(), TurnError> {
    if notice.point != ToolPoint::Result {
        return Ok(());
    }
    let mut body = notice.result.cloned().unwrap_or(serde_json::Value::Null);
    if notice.name == "read" && notice.ok {
        body = with_read_path(body, notice.arguments);
    }
    if notice.name == "agents" || notice.name == "dispatch" {
        carry_tool_children(
            verifier,
            parent,
            sources,
            receipts,
            agents,
            notice.name,
            &body,
        )
        .await;
        return Ok(());
    }
    let (session_id, agent_id) = ids(parent)?;
    match verifier
        .after_tool(ToolResult {
            tool: notice.name.to_string(),
            ok: notice.ok,
            body,
            session_id,
            agent_id,
        })
        .await
    {
        Ok(stored) => {
            if let Ok(id) = SourceId::new(stored.source_id) {
                remember(sources, id);
            }
            Ok(())
        }
        Err(err) => {
            tracing::info!(hook = "tool_result", error = %err, "keel source skipped");
            Ok(())
        }
    }
}

fn with_read_path(body: serde_json::Value, arguments: &serde_json::Value) -> serde_json::Value {
    let Some(path) = arguments.get("path").and_then(|value| value.as_str()) else {
        return body;
    };
    if path.is_empty() {
        return body;
    }
    let serde_json::Value::Object(mut object) = body else {
        return body;
    };
    if object.contains_key("path") {
        return serde_json::Value::Object(object);
    }
    object.insert(
        "path".to_string(),
        serde_json::Value::String(path.to_string()),
    );
    serde_json::Value::Object(object)
}

async fn carry_tool_children(
    verifier: &dyn Verifier,
    parent: &str,
    sources: &Mutex<Vec<SourceId>>,
    receipts: &ChildReceipts,
    agents: Option<&crate::plugins::agents::AgentCoordinator>,
    tool: &str,
    body: &serde_json::Value,
) {
    if tool == "agents" {
        let Some(agents) = agents else {
            return;
        };
        for record_id in record_ids(body) {
            let Some(child_id) = agents.child_conversation_id(parent, &record_id) else {
                continue;
            };
            let Some(receipt_id) = lookup_receipt(receipts, &child_id) else {
                tracing::info!(hook = "subagent", child = %child_id, "keel receipt missing");
                continue;
            };
            carry_receipt(verifier, parent, sources, &child_id, receipt_id).await;
        }
        return;
    }
    for child_id in direct_conversation_ids(body) {
        let Some(receipt_id) = lookup_receipt(receipts, &child_id) else {
            tracing::info!(hook = "subagent", child = %child_id, "keel receipt missing");
            continue;
        };
        carry_receipt(verifier, parent, sources, &child_id, receipt_id).await;
    }
}

fn record_ids(body: &serde_json::Value) -> Vec<String> {
    let mut ids = Vec::new();
    collect_record_ids(body, &mut ids);
    ids
}

fn collect_record_ids(body: &serde_json::Value, ids: &mut Vec<String>) {
    match body {
        serde_json::Value::Array(items) => {
            for item in items {
                collect_record_ids(item, ids);
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(id) = map.get("id").and_then(|value| value.as_str()) {
                ids.push(id.to_string());
            }
            if let Some(agents) = map.get("agents") {
                collect_record_ids(agents, ids);
            }
        }
        _ => {}
    }
}

fn direct_conversation_ids(body: &serde_json::Value) -> Vec<String> {
    let mut ids = Vec::new();
    for key in ["conversation_id", "last_conversation_id"] {
        if let Some(id) = body
            .get(key)
            .and_then(|value| value.as_str())
            .filter(|id| !id.is_empty())
        {
            ids.push(id.to_string());
        }
    }
    ids
}

async fn carry_receipt(
    verifier: &dyn Verifier,
    parent: &str,
    sources: &Mutex<Vec<SourceId>>,
    child_id: &str,
    receipt_id: VerificationId,
) {
    let (session_id, parent_agent_id) = match ids(parent) {
        Ok(pair) => pair,
        Err(err) => {
            tracing::info!(
                hook = "subagent",
                error = err.message,
                "keel receipt skipped"
            );
            return;
        }
    };
    let Ok(child_agent_id) = AgentId::new(child_id) else {
        tracing::info!(hook = "subagent", "keel receipt skipped");
        return;
    };
    let decision = match verifier
        .before_subagent_return(ChildReturn {
            session_id,
            parent_agent_id,
            child_agent_id,
            receipt_id: Some(receipt_id),
            handoff: None,
            notes: None,
        })
        .await
    {
        Ok(decision) => decision,
        Err(err) => {
            tracing::info!(hook = "subagent", error = %err, "keel receipt skipped");
            return;
        }
    };
    if !decision.allowed {
        tracing::info!(hook = "subagent", "keel receipt skipped");
        return;
    }
    if let Some(source) = decision.receipt_source {
        remember(sources, source);
        tracing::info!(hook = "subagent", "keel receipt carried");
    }
}

fn lookup_receipt(receipts: &ChildReceipts, conversation: &str) -> Option<VerificationId> {
    let guard = receipts.lock().ok()?;
    guard
        .iter()
        .rev()
        .find(|(id, _)| id == conversation)
        .map(|(_, id)| id.clone())
}

fn remember_receipt(receipts: &ChildReceipts, conversation: &str, id: VerificationId) {
    let Ok(mut guard) = receipts.lock() else {
        return;
    };
    guard.retain(|(item, _)| item != conversation);
    guard.push((conversation.to_string(), id));
    if guard.len() > MAX_CHILD_RECEIPTS {
        let extra = guard.len() - MAX_CHILD_RECEIPTS;
        guard.drain(0..extra);
    }
}

fn forget_receipt(receipts: &ChildReceipts, conversation: &str) {
    if let Ok(mut guard) = receipts.lock() {
        guard.retain(|(item, _)| item != conversation);
    }
}

fn remember(sources: &Mutex<Vec<SourceId>>, id: SourceId) {
    let Ok(mut guard) = sources.lock() else {
        return;
    };
    guard.retain(|item| item.as_str() != id.as_str());
    guard.push(id);
    if guard.len() > MAX_TURN_SOURCES {
        let extra = guard.len() - MAX_TURN_SOURCES;
        guard.drain(0..extra);
    }
}

async fn before_finish(
    verifier: &dyn Verifier,
    parent: &str,
    sources: &Mutex<Vec<SourceId>>,
    receipts: &ChildReceipts,
    done: &mut TurnDone,
) -> Result<(), TurnError> {
    let (session_id, agent_id) = match ids(parent) {
        Ok(pair) => pair,
        Err(err) => {
            tracing::info!(hook = "reply", error = err.message, "keel blocked");
            return Err(err);
        }
    };
    let inputs = sources
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    let decision = match verifier
        .before_finish(TurnClose {
            session_id,
            agent_id,
            assistant_text: done.assistant_text.clone(),
            inputs,
        })
        .await
    {
        Ok(decision) => decision,
        Err(_) => {
            tracing::info!(hook = "reply", error = UNAVAILABLE, "keel blocked");
            return Err(TurnError {
                message: UNAVAILABLE,
            });
        }
    };
    if decision.allowed {
        if let Some(id) = decision.verification_id {
            remember_receipt(receipts, parent, id);
        }
        if let Some(rendered) = decision.rendered_text.filter(|text| !text.is_empty()) {
            done.assistant_text = rendered;
        }
        tracing::info!(hook = "reply", "keel allowed");
        return Ok(());
    }
    forget_receipt(receipts, parent);
    if decision
        .feedback
        .iter()
        .any(|item| item.reason_code == ReasonCode::SourceInvalid)
    {
        if let Ok(mut guard) = sources.lock() {
            guard.clear();
        }
    }
    for item in &decision.feedback {
        done.assistant_text.push_str("\n\n");
        done.assistant_text.push_str(&reason_name(item.reason_code));
        done.assistant_text.push_str(": ");
        done.assistant_text.push_str(&item.detail);
    }
    tracing::info!(hook = "reply", "keel unverified");
    Ok(())
}

fn reason_name(code: ReasonCode) -> String {
    match serde_json::to_value(code) {
        Ok(value) => match value.as_str() {
            Some(name) => name.to_string(),
            None => "unverified".to_string(),
        },
        Err(_) => "unverified".to_string(),
    }
}

async fn before_return(
    verifier: &dyn Verifier,
    sources: &Mutex<Vec<SourceId>>,
    receipts: &ChildReceipts,
    child: &ChildReturnNotice<'_>,
) -> Result<(), TurnError> {
    if let Some(token) = receipt_token(child.child_text)
        && let Ok(receipt_id) = VerificationId::new(token)
    {
        carry_receipt(verifier, child.parent_id, sources, "child", receipt_id).await;
    }
    for child_id in &child.child_ids {
        let Some(receipt_id) = lookup_receipt(receipts, child_id) else {
            tracing::info!(hook = "subagent", child = %child_id, "keel receipt missing");
            continue;
        };
        carry_receipt(verifier, child.parent_id, sources, child_id, receipt_id).await;
    }
    Ok(())
}

fn note(hook: &'static str, result: Result<(), TurnError>) -> Result<(), TurnError> {
    match &result {
        Ok(()) => tracing::info!(hook, "keel allowed"),
        Err(err) => tracing::info!(hook, error = err.message, "keel blocked"),
    }
    result
}

fn ids(parent: &str) -> Result<(SessionId, AgentId), TurnError> {
    let session_id = SessionId::new(parent).map_err(|_| TurnError {
        message: UNAVAILABLE,
    })?;
    let agent_id = AgentId::new(parent).map_err(|_| TurnError {
        message: UNAVAILABLE,
    })?;
    Ok((session_id, agent_id))
}

fn receipt_token(text: &str) -> Option<String> {
    let marker = "keel-receipt:";
    let start = text.find(marker)? + marker.len();
    let id: String = text[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | ':'))
        .collect();
    if id.is_empty() { None } else { Some(id) }
}

fn open_keel(db: PathBuf, policy_path: PathBuf) -> Result<Keel, String> {
    let bytes = std::fs::read(policy_path).map_err(|err| err.to_string())?;
    let raw = std::env::var("KEEL_VERIFYING_KEY")
        .map_err(|_| "KEEL_VERIFYING_KEY is required".to_string())?;
    keel::open_sqlite(&db, &bytes, &raw).map_err(|err| err.to_string())
}

fn open_keel_with(
    db: PathBuf,
    policy_path: PathBuf,
    decider: Arc<dyn Decider>,
    model: &str,
) -> Result<Keel, String> {
    let bytes = std::fs::read(policy_path).map_err(|err| err.to_string())?;
    let raw = std::env::var("KEEL_VERIFYING_KEY")
        .map_err(|_| "KEEL_VERIFYING_KEY is required".to_string())?;
    keel::open_sqlite_with(
        &db,
        &bytes,
        &raw,
        decider,
        keel::Thresholds::for_model(model),
    )
    .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use keel::Decider;
    use keel::{
        CallDecision, ChildReturn, EvidenceHit, EvidenceQuery, FinishDecision, KeelError,
        ProposedCall, RawSource, Receipt, ReturnDecision, StoredSource, ToolResult, TurnClose,
        VerificationId, Verifier,
    };

    use super::{KeelPlugin, SuperGlueDecider};
    use crate::turns::{
        Completer, CompleterError, CompletionRequest, Hook, ModelReply, TurnDone, TurnPlugin,
    };

    struct Gate {
        down: bool,
    }

    #[async_trait]
    impl Verifier for Gate {
        async fn register_source(&self, _raw: RawSource) -> Result<StoredSource, KeelError> {
            Err(KeelError::Signature)
        }
        async fn submit_draft(&self, _draft: keel::Draft) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn submit_draft_with_context(
            &self,
            _draft: keel::Draft,
            _pinned: keel::PinnedContext,
        ) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn get_signed_receipt(
            &self,
            _id: &VerificationId,
        ) -> Result<Option<keel::SignedEnvelope<Receipt>>, KeelError> {
            Err(KeelError::Signature)
        }
        async fn submit_approval(
            &self,
            _attestation: keel::SignedEnvelope<keel::ApprovalAttestation>,
        ) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn reconcile_action(
            &self,
            _report: keel::ExecutionReport,
        ) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn admit_envelope(
            &self,
            _envelope: keel::SignedEnvelope<keel::HandoffEnvelope>,
        ) -> Result<StoredSource, KeelError> {
            Err(KeelError::Signature)
        }
        async fn get_receipt(&self, _id: &VerificationId) -> Result<Option<Receipt>, KeelError> {
            Err(KeelError::Signature)
        }
        async fn find_evidence(
            &self,
            _query: &EvidenceQuery,
        ) -> Result<Vec<EvidenceHit>, KeelError> {
            Err(KeelError::Signature)
        }
        async fn after_tool(&self, _result: ToolResult) -> Result<StoredSource, KeelError> {
            Err(KeelError::Signature)
        }
        async fn before_tool(&self, _call: ProposedCall) -> Result<CallDecision, KeelError> {
            Err(KeelError::Signature)
        }
        async fn before_finish(&self, _turn: TurnClose) -> Result<FinishDecision, KeelError> {
            if self.down {
                return Err(KeelError::Signature);
            }
            Ok(FinishDecision {
                allowed: false,
                reason: None,
                rendered_text: None,
                feedback: vec![keel::Feedback {
                    claim_id: None,
                    reason_code: keel::ReasonCode::RawQuantity,
                    detail: "The count is 17.".to_string(),
                    missing: Vec::new(),
                }],
                verification_id: None,
            })
        }
        async fn before_subagent_return(
            &self,
            _child: ChildReturn,
        ) -> Result<ReturnDecision, KeelError> {
            Ok(ReturnDecision {
                allowed: false,
                reason: None,
                notes_source: None,
                receipt_source: None,
            })
        }
    }

    #[tokio::test]
    async fn an_unverified_reply_names_the_failed_sentence() {
        let plugin = KeelPlugin::ready(Arc::new(Gate { down: false }));
        let mut done = TurnDone {
            user_text: "hi".to_string(),
            assistant_text: "The sky is clear. The count is 17.".to_string(),
        };
        match plugin.on(Hook::AfterModel(&mut done)).await {
            Ok(()) => {}
            Err(err) => panic!("reply was dropped: {}", err.message),
        }
        assert!(
            done.assistant_text
                .starts_with("The sky is clear. The count is 17.")
        );
        assert!(
            done.assistant_text
                .contains("raw_quantity: The count is 17.")
        );
        assert!(!done.assistant_text.contains("Not verified."));
        assert!(!done.assistant_text.contains("raw_quantity: The sky"));
    }

    #[tokio::test]
    async fn a_store_error_blocks_the_reply() {
        let plugin = KeelPlugin::ready(Arc::new(Gate { down: true }));
        let mut done = TurnDone {
            user_text: "hi".to_string(),
            assistant_text: "unverified".to_string(),
        };
        let err = match plugin.on(Hook::AfterModel(&mut done)).await {
            Err(err) => err,
            Ok(()) => panic!("store error was ignored"),
        };
        assert_eq!(err.message, "keel is unavailable");
        assert_eq!(done.assistant_text, "unverified");
    }

    struct Capture {
        seen: Mutex<Vec<String>>,
        bodies: Mutex<Vec<serde_json::Value>>,
    }

    fn stored(id: &str) -> keel::StoredSource {
        keel::StoredSource {
            source_id: id.to_string(),
            source_hash: String::new(),
            normalizer_version: String::new(),
            trust_tier: "provisional".to_string(),
            floor_tier: "provisional".to_string(),
            citable: true,
            quarantined: false,
            invalid: false,
            failure_count: 0,
            text: String::new(),
            raw_hash: String::new(),
            adapter_id: "tool".to_string(),
            adapter_version: "1".to_string(),
            retrieved_at_ms: None,
            locale: None,
            numbers: Vec::new(),
            origins: Vec::new(),
        }
    }

    #[async_trait]
    impl Verifier for Capture {
        async fn register_source(&self, _raw: RawSource) -> Result<StoredSource, KeelError> {
            Err(KeelError::Signature)
        }
        async fn submit_draft(&self, _draft: keel::Draft) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn submit_draft_with_context(
            &self,
            _draft: keel::Draft,
            _pinned: keel::PinnedContext,
        ) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn get_signed_receipt(
            &self,
            _id: &VerificationId,
        ) -> Result<Option<keel::SignedEnvelope<Receipt>>, KeelError> {
            Err(KeelError::Signature)
        }
        async fn submit_approval(
            &self,
            _attestation: keel::SignedEnvelope<keel::ApprovalAttestation>,
        ) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn reconcile_action(
            &self,
            _report: keel::ExecutionReport,
        ) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn admit_envelope(
            &self,
            _envelope: keel::SignedEnvelope<keel::HandoffEnvelope>,
        ) -> Result<StoredSource, KeelError> {
            Err(KeelError::Signature)
        }
        async fn get_receipt(&self, _id: &VerificationId) -> Result<Option<Receipt>, KeelError> {
            Err(KeelError::Signature)
        }
        async fn find_evidence(
            &self,
            _query: &EvidenceQuery,
        ) -> Result<Vec<EvidenceHit>, KeelError> {
            Err(KeelError::Signature)
        }
        async fn after_tool(&self, result: ToolResult) -> Result<StoredSource, KeelError> {
            let mut bodies = match self.bodies.lock() {
                Ok(guard) => guard,
                Err(err) => err.into_inner(),
            };
            bodies.push(result.body);
            Ok(stored("src_tool"))
        }
        async fn before_tool(&self, _call: ProposedCall) -> Result<CallDecision, KeelError> {
            Err(KeelError::Signature)
        }
        async fn before_finish(&self, turn: TurnClose) -> Result<FinishDecision, KeelError> {
            let mut seen = match self.seen.lock() {
                Ok(guard) => guard,
                Err(err) => err.into_inner(),
            };
            seen.extend(turn.inputs.iter().map(|id| id.as_str().to_string()));
            Ok(FinishDecision {
                allowed: true,
                reason: None,
                rendered_text: Some(turn.assistant_text),
                feedback: Vec::new(),
                verification_id: None,
            })
        }
        async fn before_subagent_return(
            &self,
            _child: ChildReturn,
        ) -> Result<ReturnDecision, KeelError> {
            Ok(ReturnDecision {
                allowed: true,
                reason: None,
                notes_source: None,
                receipt_source: None,
            })
        }
    }

    #[tokio::test]
    async fn a_tool_source_is_passed_to_the_reply() {
        let capture = Arc::new(Capture {
            seen: Mutex::new(Vec::new()),
            bodies: Mutex::new(Vec::new()),
        });
        let plugin = KeelPlugin::ready(Arc::clone(&capture) as Arc<dyn Verifier>);
        let args = serde_json::json!({});
        let body = serde_json::json!({"text": "ok"});
        let notice = crate::turns::ToolNotice {
            command_id: "c",
            name: "read",
            point: crate::turns::ToolPoint::Result,
            ok: true,
            error: "",
            arguments: &args,
            result: Some(&body),
        };
        match plugin.on(Hook::Tool(&notice)).await {
            Ok(()) => {}
            Err(err) => panic!("{}", err.message),
        }
        let mut done = TurnDone {
            user_text: "hi".to_string(),
            assistant_text: "The file is present.".to_string(),
        };
        match plugin.on(Hook::AfterModel(&mut done)).await {
            Ok(()) => {}
            Err(err) => panic!("{}", err.message),
        }
        let seen = match capture.seen.lock() {
            Ok(guard) => guard.clone(),
            Err(err) => err.into_inner().clone(),
        };
        assert_eq!(seen, vec!["src_tool".to_string()]);
        let bodies = match capture.bodies.lock() {
            Ok(guard) => guard.clone(),
            Err(err) => err.into_inner().clone(),
        };
        assert_eq!(bodies, vec![serde_json::json!({"text": "ok"})]);
    }

    #[tokio::test]
    async fn a_read_result_keeps_the_path_argument() {
        let capture = Arc::new(Capture {
            seen: Mutex::new(Vec::new()),
            bodies: Mutex::new(Vec::new()),
        });
        let plugin = KeelPlugin::ready(Arc::clone(&capture) as Arc<dyn Verifier>);
        let args = serde_json::json!({"path": "crates/harn/src/turns/hub.rs"});
        let body =
            serde_json::json!({"ok": true, "text": "fn hub() {}", "start": 400, "lines": 20});
        let notice = crate::turns::ToolNotice {
            command_id: "c",
            name: "read",
            point: crate::turns::ToolPoint::Result,
            ok: true,
            error: "",
            arguments: &args,
            result: Some(&body),
        };
        match plugin.on(Hook::Tool(&notice)).await {
            Ok(()) => {}
            Err(err) => panic!("{}", err.message),
        }
        let bodies = match capture.bodies.lock() {
            Ok(guard) => guard.clone(),
            Err(err) => err.into_inner().clone(),
        };
        assert_eq!(
            bodies[0]["path"],
            serde_json::json!("crates/harn/src/turns/hub.rs")
        );
    }

    struct Carry {
        inputs: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl Verifier for Carry {
        async fn register_source(&self, _raw: RawSource) -> Result<StoredSource, KeelError> {
            Err(KeelError::Signature)
        }
        async fn submit_draft(&self, _draft: keel::Draft) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn submit_draft_with_context(
            &self,
            _draft: keel::Draft,
            _pinned: keel::PinnedContext,
        ) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn get_signed_receipt(
            &self,
            _id: &VerificationId,
        ) -> Result<Option<keel::SignedEnvelope<Receipt>>, KeelError> {
            Err(KeelError::Signature)
        }
        async fn submit_approval(
            &self,
            _attestation: keel::SignedEnvelope<keel::ApprovalAttestation>,
        ) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn reconcile_action(
            &self,
            _report: keel::ExecutionReport,
        ) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn admit_envelope(
            &self,
            _envelope: keel::SignedEnvelope<keel::HandoffEnvelope>,
        ) -> Result<StoredSource, KeelError> {
            Err(KeelError::Signature)
        }
        async fn get_receipt(&self, _id: &VerificationId) -> Result<Option<Receipt>, KeelError> {
            Err(KeelError::Signature)
        }
        async fn find_evidence(
            &self,
            _query: &EvidenceQuery,
        ) -> Result<Vec<EvidenceHit>, KeelError> {
            Err(KeelError::Signature)
        }
        async fn after_tool(&self, _result: ToolResult) -> Result<StoredSource, KeelError> {
            Ok(stored("src_tool"))
        }
        async fn before_tool(&self, _call: ProposedCall) -> Result<CallDecision, KeelError> {
            Err(KeelError::Signature)
        }
        async fn before_finish(&self, turn: TurnClose) -> Result<FinishDecision, KeelError> {
            if turn.assistant_text.starts_with("child-ok") {
                return Ok(FinishDecision {
                    allowed: true,
                    reason: None,
                    rendered_text: Some(turn.assistant_text),
                    feedback: Vec::new(),
                    verification_id: Some(match VerificationId::new("v_child") {
                        Ok(id) => id,
                        Err(err) => panic!("{err}"),
                    }),
                });
            }
            if turn.assistant_text.starts_with("reject") {
                return Ok(FinishDecision {
                    allowed: false,
                    reason: None,
                    rendered_text: None,
                    feedback: Vec::new(),
                    verification_id: None,
                });
            }
            let mut inputs = match self.inputs.lock() {
                Ok(guard) => guard,
                Err(err) => err.into_inner(),
            };
            inputs.extend(turn.inputs.iter().map(|id| id.as_str().to_string()));
            Ok(FinishDecision {
                allowed: true,
                reason: None,
                rendered_text: Some(turn.assistant_text),
                feedback: Vec::new(),
                verification_id: None,
            })
        }
        async fn before_subagent_return(
            &self,
            child: ChildReturn,
        ) -> Result<ReturnDecision, KeelError> {
            let receipt_source = match child.receipt_id {
                Some(id) => Some(match keel::SourceId::new(format!("src_{}", id.as_str())) {
                    Ok(source) => source,
                    Err(err) => panic!("{err}"),
                }),
                None => None,
            };
            Ok(ReturnDecision {
                allowed: receipt_source.is_some(),
                reason: None,
                notes_source: None,
                receipt_source,
            })
        }
    }

    fn inputs_of(carry: &Carry) -> Vec<String> {
        match carry.inputs.lock() {
            Ok(guard) => guard.clone(),
            Err(err) => err.into_inner().clone(),
        }
    }

    async fn finish(plugin: &KeelPlugin, text: &str) {
        let mut done = TurnDone {
            user_text: "hi".to_string(),
            assistant_text: text.to_string(),
        };
        match plugin.on(Hook::AfterModel(&mut done)).await {
            Ok(()) => {}
            Err(err) => panic!("{}", err.message),
        }
    }

    #[tokio::test]
    async fn a_verified_child_receipt_reaches_the_parent() {
        let dir = std::env::temp_dir().join(format!(
            "keel-carry-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(dir.join(".agents").join("parent")).expect("dir");
        std::fs::write(
            dir.join(".agents").join("parent").join("records.json"),
            r#"[{"id":"rec1","parent_id":"parent","child_id":"childconv","label":"scout","profile":"explorer","state":"completed","run_number":1,"current_step":"","result":"done","error":"","created_at":"0","updated_at":"0","delivered":false}]"#,
        )
        .expect("records");
        let coordinator = crate::plugins::agents::AgentCoordinator::new(dir);
        let carry = Arc::new(Carry {
            inputs: Mutex::new(Vec::new()),
        });
        let mut root = KeelPlugin::ready(Arc::clone(&carry) as Arc<dyn Verifier>);
        root.agents = Some(coordinator);
        let child = root.bound("childconv");
        let parent = root.bound("parent");
        finish(&child, "child-ok").await;

        let args = serde_json::json!({});
        let body = serde_json::json!({"agents": [{"id": "rec1"}]});
        let notice = crate::turns::ToolNotice {
            command_id: "c",
            name: "agents",
            point: crate::turns::ToolPoint::Result,
            ok: true,
            error: "",
            arguments: &args,
            result: Some(&body),
        };
        match parent.on(Hook::Tool(&notice)).await {
            Ok(()) => {}
            Err(err) => panic!("{}", err.message),
        }
        finish(&parent, "The finding stands.").await;
        assert_eq!(inputs_of(&carry), vec!["src_v_child".to_string()]);

        let later = root.bound("parent");
        let returned = crate::turns::ChildReturnNotice {
            parent_id: "parent",
            child_text: "results",
            child_ids: vec!["childconv".to_string()],
        };
        match later.on(Hook::BeforeSubagentReturn(&returned)).await {
            Ok(()) => {}
            Err(err) => panic!("{}", err.message),
        }
        finish(&later, "The finding still stands.").await;
        assert_eq!(
            inputs_of(&carry),
            vec!["src_v_child".to_string(), "src_v_child".to_string()]
        );

        finish(&child, "reject").await;
        let skipped = root.bound("parent");
        match skipped.on(Hook::BeforeSubagentReturn(&returned)).await {
            Ok(()) => {}
            Err(err) => panic!("missing receipt wedged the turn: {}", err.message),
        }
        finish(&skipped, "No receipt here.").await;
        assert_eq!(inputs_of(&carry).len(), 2);
    }

    struct FixedReply {
        text: String,
    }

    impl Completer for FixedReply {
        fn complete<'a>(
            &'a self,
            _request: CompletionRequest<'a>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>,
        > {
            let text = self.text.clone();
            Box::pin(async move { Ok(ModelReply { text, usage: None }) })
        }
    }

    fn choice() -> keel::ChoiceCall {
        keel::ChoiceCall {
            template_id: "numeral_class".to_string(),
            prompt: "Classify.".to_string(),
            options: vec![
                keel::ChoiceOption {
                    id: "quantity".to_string(),
                    label: "quantity".to_string(),
                },
                keel::ChoiceOption {
                    id: "version".to_string(),
                    label: "version".to_string(),
                },
            ],
            data: "<data>1.95</data>".to_string(),
        }
    }

    #[tokio::test]
    async fn a_model_decider_accepts_a_known_option() {
        let decider = SuperGlueDecider {
            completer: Arc::new(FixedReply {
                text: "{\"option_id\":\"version\"}".to_string(),
            }),
            model: "test-model".to_string(),
        };
        let answer = match decider.choose(&choice()).await {
            Ok(answer) => answer,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(answer.option_id, "version");
        assert_eq!(answer.model_id, "test-model");
    }

    #[tokio::test]
    async fn a_model_decider_fails_closed() {
        let garbage = SuperGlueDecider {
            completer: Arc::new(FixedReply {
                text: "not json".to_string(),
            }),
            model: "test-model".to_string(),
        };
        match garbage.choose(&choice()).await {
            Err(keel::DecideError::Failed) => {}
            Ok(_) => panic!("garbage was accepted"),
            Err(err) => panic!("{err}"),
        }
        let unknown = SuperGlueDecider {
            completer: Arc::new(FixedReply {
                text: "{\"option_id\":\"maybe\"}".to_string(),
            }),
            model: "test-model".to_string(),
        };
        match unknown.choose(&choice()).await {
            Err(keel::DecideError::UnknownOption) => {}
            Ok(_) => panic!("unknown option was accepted"),
            Err(err) => panic!("{err}"),
        }
    }

    #[test]
    fn a_metadata_catalog_does_not_open_keel() {
        let context = crate::turns::PluginContext::from_environment();
        assert!(context.keel.is_idle());
    }
}
