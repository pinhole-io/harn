use super::*;

impl TurnHub {
    pub(crate) async fn act_answer(
        &self,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        tools: &superglue::tools::ToolRegistry,
        workflow: &WorkflowSpec,
    ) -> Result<Finished, TurnStop> {
        let mut prompt = with_workflow_prompt(prompt, workflow);
        let (answer_tools, mcp_names) = answer_registry(tools).await;
        let names = answer_tools.list_specs().await;
        let has_plan = names.iter().any(|spec| spec.name == "plan");
        let has_skill = names.iter().any(|spec| spec.name == "skill");
        let has_agents = names.iter().any(|spec| spec.name == "agents");
        let has_dispatch = names.iter().any(|spec| spec.name == "dispatch");
        let has_schedules = names.iter().any(|spec| spec.name == "schedules");
        prompt.volatile.push(answer_lane_note(
            has_plan,
            has_skill,
            has_agents,
            has_dispatch,
            has_schedules,
            &mcp_names,
        ));
        let tracker = Arc::new(Mutex::new(FailureTracker::default()));
        let rounds = if has_plan
            || has_skill
            || has_agents
            || has_dispatch
            || has_schedules
            || !mcp_names.is_empty()
        {
            2
        } else {
            0
        };
        let tools = if rounds == 0 {
            superglue::tools::ToolRegistry::new()
        } else {
            answer_tools
        };
        self.drive_limited(
            job,
            prep,
            &prompt,
            &tools,
            super::super::ToolRoundLimit {
                max_tool_rounds: rounds,
                failures: tracker,
                answer_after_tool_cap: false,
            },
        )
        .await
    }

    pub(crate) async fn record_saved_plan(
        &self,
        tools: &superglue::tools::ToolRegistry,
        job: &Job,
        state: &mut RunState,
    ) {
        if state.plan.is_empty() {
            return;
        }
        let saved =
            saved_plan::save_drafted_plan(tools, &job.prompt, &state.plan, &state.success_criteria)
                .await;
        match saved {
            Ok(saved) => {
                if let Some(old) = state.saved_plan_id.clone()
                    && old != saved.public_id
                {
                    let _ = saved_plan::set_status(tools, &old, "abandoned").await;
                }
                if let Err(error) = saved_plan::set_status(tools, &saved.public_id, "active").await
                {
                    tracing::warn!(error = %error, "saved plan was not marked active");
                }
                state.saved_plan_id = Some(saved.public_id);
                state.saved_task_refs = saved.task_refs;
                state.saved_plan_error.clear();
            }
            Err(error) => {
                state.saved_plan_id = None;
                state.saved_task_refs.clear();
                state.saved_plan_error = error;
            }
        }
    }

    pub(crate) async fn draft_plan(
        &self,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        workflow: &WorkflowSpec,
    ) -> Result<Vec<Step>, TurnStop> {
        if !workflow.outline.is_empty() {
            return Ok(outline_steps(workflow));
        }
        let plan_prompt = draft_prompt(&workflow.prompt, &job.prompt);
        let mut messages = {
            let mut messages = prep.messages.clone();
            messages.push(TurnMessage {
                role: TurnRole::User,
                text: plan_prompt,
                images: Vec::new(),
            });
            messages
        };
        let source = if job.unattended {
            &self.unattended_tools
        } else {
            &self.tools
        };
        let tools = intersect_tools(source, DRAFT_READ_TOOLS).await;
        let tracker = Arc::new(Mutex::new(FailureTracker::default()));
        // The draft uses the turn round budget. A private cap can end the read
        // before the model can reply with the plan.
        let finished = self
            .drive_limited(
                job,
                &TurnPrep {
                    messages: messages.clone(),
                },
                prompt,
                &tools,
                super::super::ToolRoundLimit {
                    max_tool_rounds: workflow.max_rounds.max(1),
                    failures: Arc::clone(&tracker),
                    answer_after_tool_cap: true,
                },
            )
            .await?;
        if let Some(plan) = parse_plan(&finished.reply.text) {
            return Ok(plan);
        }
        messages.push(TurnMessage {
            role: TurnRole::Assistant,
            text: finished.reply.text.clone(),
            images: Vec::new(),
        });
        messages.push(TurnMessage {
            role: TurnRole::User,
            text: "That reply is not a plan. Reply with the JSON object only.".to_string(),
            images: Vec::new(),
        });
        let finished = self
            .drive_limited(
                job,
                &TurnPrep { messages },
                prompt,
                &tools,
                super::super::ToolRoundLimit {
                    max_tool_rounds: workflow.max_rounds.max(1),
                    failures: tracker,
                    answer_after_tool_cap: true,
                },
            )
            .await?;
        parse_plan(&finished.reply.text).ok_or(TurnStop::Static("invalid plan"))
    }

    pub(crate) async fn publish_interaction(&self, event: &crate::turns::plugin::InteractionEvent) {
        let plugins = self.inner.lock().await.plugins.clone();
        crate::turns::plugin::notify_interaction(&plugins, event).await;
    }
}

pub(super) fn answer_lane_note(
    has_plan: bool,
    has_skill: bool,
    has_agents: bool,
    has_dispatch: bool,
    has_schedules: bool,
    mcp: &[String],
) -> String {
    if mcp.is_empty() && !has_agents && !has_dispatch && !has_schedules {
        return answer_lane_base(has_plan, has_skill);
    }
    let mut names = Vec::new();
    if has_plan {
        names.push("plan".to_string());
    }
    if has_skill {
        names.push("skill".to_string());
    }
    if has_agents {
        names.push("agents".to_string());
    }
    if has_dispatch {
        names.push("dispatch".to_string());
    }
    if has_schedules {
        names.push("schedules".to_string());
    }
    names.extend(mcp.iter().cloned());
    let listed = names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut note = format!(
        "This turn can answer with these tools: {listed}. \
Do not claim you opened a file, listed a directory, or ran a command."
    );
    if has_agents || has_dispatch {
        note.push_str(" `agents` or `dispatch` starts work in another conversation.");
    }
    if has_plan {
        note.push_str(" A plan id is real only when `plan` returns it. Do not invent one.");
    }
    if has_skill {
        note.push_str(
            " A Harn skill is saved only when `skill` returns ok. Do not write skill files by hand.",
        );
    }
    note
}

pub(super) fn answer_lane_base(has_plan: bool, has_skill: bool) -> String {
    match (has_plan, has_skill) {
        (true, true) => "This turn can answer, save a plan, or manage a Harn skill. \
The tools are `plan` and `skill`. \
Do not claim you opened a file, listed a directory, or ran a command. \
A plan id is real only when `plan` returns it. Do not invent one. \
A Harn skill is saved only when `skill` returns ok. Do not write skill files by hand."
            .to_string(),
        (true, false) => "This turn can answer, and it can save a plan. The only tool is `plan`. \
Do not claim you opened a file, listed a directory, or ran a command. \
A plan id is real only when `plan` returns it. Do not invent one."
            .to_string(),
        (false, true) => {
            "This turn can answer, and it can manage a Harn skill. The only tool is `skill`. \
Do not claim you opened a file, listed a directory, or ran a command. \
A Harn skill is saved only when `skill` returns ok. Do not write skill files by hand."
                .to_string()
        }
        (false, false) => "No tools are available on this turn. Answer from knowledge only. \
Do not claim you opened a file or listed a directory. Do not write a tool call. \
Do not invent a saved plan id."
            .to_string(),
    }
}

pub(super) fn draft_prompt(workflow_prompt: &str, request: &str) -> String {
    format!(
        "{workflow_prompt}\n\nRead each named file once with the read tool. \
Then stop calling tools and reply with JSON only. \
Write the steps this request needs. Use as many as the work needs, and no more. \
A step is one action. Do not pad the list to a count, and do not collapse the work to fit a count. \
When a file lists acceptance checks, the plan must meet each check. \
The checks are not a script for the steps. \
JSON shape: {{\"steps\":[{{\"id\":\"1\",\"intent\":\"...\",\
\"tools\":[\"read\"],\"expected\":\"...\",\"risk\":\"read|write|destructive\"}}]}}.\n\nRequest:\n{request}"
    )
}
