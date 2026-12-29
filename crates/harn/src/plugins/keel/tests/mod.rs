use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use keel::Decider;
use keel::{
    CallDecision, ChildReturn, EvidenceHit, EvidenceQuery, FinishDecision, KeelError, ProposedCall,
    RawSource, Receipt, ReturnDecision, StoredSource, ToolResult, TurnClose, VerificationId,
    Verifier,
};

use super::{KeelPlugin, SuperGlueDecider};
use crate::turns::{
    Completer, CompleterError, CompletionRequest, Hook, ModelReply, TurnDone, TurnPlugin,
};

mod reply_tests;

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
    async fn reconcile_action(&self, _report: keel::ExecutionReport) -> Result<Receipt, KeelError> {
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
    async fn find_evidence(&self, _query: &EvidenceQuery) -> Result<Vec<EvidenceHit>, KeelError> {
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
    async fn reconcile_action(&self, _report: keel::ExecutionReport) -> Result<Receipt, KeelError> {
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
    async fn find_evidence(&self, _query: &EvidenceQuery) -> Result<Vec<EvidenceHit>, KeelError> {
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
    async fn reconcile_action(&self, _report: keel::ExecutionReport) -> Result<Receipt, KeelError> {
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
    async fn find_evidence(&self, _query: &EvidenceQuery) -> Result<Vec<EvidenceHit>, KeelError> {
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
            Some(id) => keel::SourceId::new(format!("src_{}", id.as_str())).ok(),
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
