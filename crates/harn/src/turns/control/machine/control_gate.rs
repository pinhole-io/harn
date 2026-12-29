use super::*;

impl TurnHub {
    /// Run triage, then the lane for the selected workflow.
    pub(in crate::turns) async fn run_control(
        self: &Arc<Self>,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        tools: &superglue::tools::ToolRegistry,
    ) -> Result<Finished, TurnStop> {
        let orchestrate =
            self.agent.swarm && self.coordination == crate::config::CoordinationMode::Orchestrate;
        if orchestrate {
            return crate::plugins::agents::run_orchestrate(self, job, prep, prompt, tools).await;
        }
        let decision = if self.drivers.len() == 1 {
            sole_driver_decision(&self.workflows, &self.drivers)
        } else {
            let pick = self.choose_path(job, &job.prompt).await?;
            let allowed: Vec<&str> = self.drivers.iter().map(|driver| driver.id()).collect();
            triage(&self.workflows, Some(&pick), &allowed, &self.drivers)
        };
        {
            let previous = self.run_state.lock().await.take();
            let mut state = decision.state.clone();
            if let Some(previous) = previous {
                keep_unfinished_plan(previous, &mut state);
            }
            *self.run_state.lock().await = Some(state);
        }
        tracing::debug!(
            workflow = %decision.state.workflow_id,
            lane = %decision.state.lane,
            "control triage"
        );
        let driver = self
            .drivers
            .iter()
            .find(|driver| driver.id() == decision.state.lane)
            .cloned()
            .or_else(|| {
                self.drivers
                    .iter()
                    .find(|driver| driver.id() == "tool_loop")
                    .cloned()
            });
        let finished = match driver {
            Some(driver) => {
                driver
                    .run(self, job, prep, prompt, tools, &decision.workflow)
                    .await?
            }
            None => {
                self.act_tool_loop(job, prep, prompt, tools, &decision.workflow, TOOL_LOOP)
                    .await?
            }
        };
        let mut state = self.run_state.lock().await.take().unwrap_or(decision.state);
        let verify = self
            .verifiers
            .get(&state.verifier_id)
            .verify(&state, tools)
            .await;
        state.verified = verify.confidence > 0.0;
        state.verify_evidence = verify.evidence.clone();
        let finished = respond(finished, &state, &verify);
        state.pending_approval = None;
        state.failure_signatures.clear();
        if (state.step_idx as usize) < state.plan.len() {
            // The next turn continues this plan instead of drafting again.
            *self.run_state.lock().await = Some(state);
        } else {
            state.clear_finished();
            *self.run_state.lock().await = None;
        }
        Ok(finished)
    }

    /// Ask Jev which workflow and lane to use for this turn.
    pub(super) async fn choose_path(
        &self,
        job: &Job,
        triage_text: &str,
    ) -> Result<ChooserPick, TurnStop> {
        let lanes: Vec<(&'static str, &'static str)> = self
            .drivers
            .iter()
            .map(|driver| (driver.id(), driver.chooser_line()))
            .collect();
        let reply = self
            .completer
            .choose(ChooseRequest {
                request: triage_text,
                workflows: &self.workflows,
                lanes: &lanes,
                cancel: job.cancel.clone(),
            })
            .await;
        match reply {
            Ok(pick) => Ok(pick),
            Err(CompleterError::Cancelled) => Err(TurnStop::Static(TURN_CANCELLED)),
            Err(error) => {
                tracing::warn!(error = %chooser_reason(&error), "chooser failed");
                Ok(ChooserPick {
                    workflow_id: None,
                    lane: None,
                })
            }
        }
    }

    pub(crate) async fn act_tool_loop(
        &self,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        tools: &superglue::tools::ToolRegistry,
        workflow: &WorkflowSpec,
        lane: LoopLane,
    ) -> Result<Finished, TurnStop> {
        let mut prompt = with_workflow_prompt(prompt, workflow);
        if !lane.prompt.is_empty() {
            prompt.volatile.push(lane.prompt.to_string());
        }
        let scoped = intersect_tools(tools, &workflow.tools).await;
        let scoped = if lane.allowlist.is_empty() {
            scoped
        } else {
            let names = lane
                .allowlist
                .iter()
                .map(|name| (*name).to_string())
                .collect::<Vec<_>>();
            intersect_tools(&scoped, &names).await
        };
        let rounds = workflow.max_rounds.max(1);
        let tracker = Arc::new(Mutex::new(FailureTracker::default()));
        let result = self
            .drive_limited(
                job,
                prep,
                &prompt,
                &scoped,
                super::super::ToolRoundLimit {
                    max_tool_rounds: rounds,
                    failures: Arc::clone(&tracker),
                    answer_after_tool_cap: false,
                },
            )
            .await;
        let tracker = tracker.lock().await;
        if tracker.stuck {
            if let Ok(mut finished) = result {
                finished.reply.text = format!(
                    "{}\n\nStopped: the same tool failure repeated.",
                    finished.reply.text
                );
                return Ok(finished);
            }
            return Err(TurnStop::Static("same tool failure twice"));
        }
        result
    }

    pub(crate) async fn risk_gate(
        &self,
        job: &Job,
        step: &Step,
        state: &RunState,
    ) -> Result<GateOutcome, TurnStop> {
        let risk = effective_risk(step);
        match risk {
            Risk::Read => Ok(GateOutcome::Continue),
            Risk::Write if self.skip_approvals => Ok(GateOutcome::Continue),
            Risk::Write | Risk::Destructive => {
                if job.unattended {
                    return Ok(GateOutcome::Refuse(format!(
                        "step {} requires approval ({})",
                        step.id,
                        risk.as_str()
                    )));
                }
                let question = InputQuestion::Approval {
                    tool: format!("plan-step:{}", step.id),
                    resources: vec![format!("workflow://{}", state.workflow_id)],
                    detail: format!("Step {} ({}) : {}", step.id, risk.as_str(), step.intent),
                };
                {
                    let mut slot = self.run_state.lock().await;
                    if let Some(run) = slot.as_mut() {
                        run.pending_approval = Some(Pause {
                            command_id: job.command_id.clone(),
                            step_id: step.id.clone(),
                            risk,
                        });
                    }
                }
                let answer = match self.ask(question).await {
                    Ok(answer) => answer,
                    Err(_) => {
                        if let Some(run) = self.run_state.lock().await.as_mut() {
                            run.pending_approval = None;
                        }
                        self.publish_interaction(
                            &crate::turns::plugin::InteractionEvent::QuestionUnanswered {
                                kind: "plan_step".into(),
                            },
                        )
                        .await;
                        return Err(TurnStop::Static("plan step approval unavailable"));
                    }
                };
                if let Some(run) = self.run_state.lock().await.as_mut() {
                    run.pending_approval = None;
                }
                let decision = match &answer {
                    InputAnswer::Approval { decision, .. } => *decision,
                    _ => return Err(TurnStop::Static("invalid plan step approval")),
                };
                self.publish_interaction(
                    &crate::turns::plugin::InteractionEvent::PlanStepApproval {
                        step_id: step.id.clone(),
                        risk: risk.as_str().to_string(),
                        decision,
                    },
                )
                .await;
                match answer {
                    InputAnswer::Approval {
                        decision: ApprovalDecision::Allow,
                        ..
                    } => Ok(GateOutcome::Continue),
                    InputAnswer::Approval {
                        decision: ApprovalDecision::Deny,
                        ..
                    } => Ok(GateOutcome::Refuse(format!(
                        "user refused step {}",
                        step.id
                    ))),
                    _ => Err(TurnStop::Static("invalid plan step approval")),
                }
            }
        }
    }
}
