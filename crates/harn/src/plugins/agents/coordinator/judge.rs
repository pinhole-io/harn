use super::*;

impl AgentCoordinator {
    /// Commit each named worktree that a ready judge is about to inspect.
    pub(super) async fn commit_before_judges(
        self: &Arc<Self>,
        parent_id: &str,
        run_id: &str,
        max_parallel: u32,
    ) {
        let ids: Vec<String> = {
            let _guard = self.runs.lock().await;
            let Some(run) = load_run(&run_dir(&self.root, parent_id, run_id)) else {
                return;
            };
            let modes: Vec<&swarm::WorktreeMode> = ready_ids(&run, max_parallel)
                .iter()
                .filter_map(|id| run.tasks.iter().find(|task| task.id == *id))
                .filter_map(|task| swarm::judged_named_mode(&run, task))
                .collect();
            run.tasks
                .iter()
                .filter(|task| {
                    task.brief.role.spec().awaits_verify
                        && task.status == TaskStatus::AwaitingVerify
                        && modes.contains(&&task.brief.worktree)
                })
                .map(|task| task.id.clone())
                .collect()
        };
        if !ids.is_empty() {
            self.commit_named_wave_worktrees(parent_id, &ids).await;
        }
    }

    /// Ensure each workspace group of `AwaitingVerify` implementers in `impl_ids` has one tester and one reviewer.
    pub(in super::super) async fn ensure_auto_judges(
        self: &Arc<Self>,
        parent_id: &str,
        impl_ids: &[String],
    ) -> Result<Vec<String>, &'static str> {
        #[derive(PartialEq, Eq)]
        enum JudgeGroupKey {
            Shared,
            Named(String),
            Isolated(String),
        }

        let (run_id, judge_ids) = {
            let _guard = self.runs.lock().await;
            let Some(run_id) = open_run_id(&self.root, parent_id) else {
                return Ok(Vec::new());
            };
            let dir = run_dir(&self.root, parent_id, &run_id);
            let Some(mut run) = load_run(&dir) else {
                return Ok(Vec::new());
            };
            if run.status != swarm::RunStatus::Active {
                return Ok(Vec::new());
            }
            let mut used_labels: HashSet<String> = run
                .tasks
                .iter()
                .filter(|task| !task.status.terminal())
                .map(|task| task.brief.label.clone())
                .collect();
            let mut groups: Vec<(JudgeGroupKey, Vec<swarm::SwarmTask>)> = Vec::new();
            for impl_id in impl_ids {
                let Some(impl_task) = run
                    .tasks
                    .iter()
                    .find(|task| task.id == *impl_id && task.status == TaskStatus::AwaitingVerify)
                    .cloned()
                else {
                    continue;
                };
                let key = match &impl_task.brief.worktree {
                    swarm::WorktreeMode::Shared => JudgeGroupKey::Shared,
                    swarm::WorktreeMode::Named(slug) => JudgeGroupKey::Named(slug.clone()),
                    swarm::WorktreeMode::Isolated => JudgeGroupKey::Isolated(impl_task.id.clone()),
                };
                if let Some((_, tasks)) = groups.iter_mut().find(|(k, _)| *k == key) {
                    tasks.push(impl_task);
                } else {
                    groups.push((key, vec![impl_task]));
                }
            }
            let mut judge_ids = Vec::new();
            let mut added = false;
            for (key, group) in groups {
                let group_impl_ids: Vec<String> = group.iter().map(|t| t.id.clone()).collect();
                let mut group_scope = Vec::new();
                for task in &group {
                    for entry in &task.brief.scope {
                        if !group_scope.contains(entry) {
                            group_scope.push(entry.clone());
                        }
                    }
                }
                let judge_worktree = match &key {
                    JudgeGroupKey::Shared => swarm::WorktreeMode::Shared,
                    JudgeGroupKey::Named(slug) => swarm::WorktreeMode::Named(slug.clone()),
                    JudgeGroupKey::Isolated(_) => swarm::WorktreeMode::Isolated,
                };
                let label_hint = if group.len() == 1 {
                    group[0].brief.label.clone()
                } else {
                    match &key {
                        JudgeGroupKey::Named(slug) => format!("{slug} ({})", group.len()),
                        _ => format!("wave ({} tasks)", group.len()),
                    }
                };
                let summary_titles = group
                    .iter()
                    .map(|t| t.brief.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let objectives = group
                    .iter()
                    .map(|t| format!("- {}: {}", t.brief.label, t.brief.objective))
                    .collect::<Vec<_>>()
                    .join("\n");
                let place_word = match &key {
                    JudgeGroupKey::Shared => "workspace",
                    JudgeGroupKey::Named(_) | JudgeGroupKey::Isolated(_) => "worktree",
                };
                let existing_tester = run
                    .tasks
                    .iter()
                    .find(|task| {
                        task.brief.role == Role::Tester
                            && !matches!(task.status, TaskStatus::Failed | TaskStatus::Stopped)
                            && judge_matches_group(task, &group, &run)
                    })
                    .map(|task| task.id.clone());
                let tester_id = if let Some(id) = existing_tester {
                    judge_ids.push(id.clone());
                    id
                } else {
                    let id = unique_id();
                    let label = auto_judge_label("Verify", &label_hint, &mut used_labels);
                    let objective = format!(
                        "Run the relevant build and test checks for `{summary_titles}` in this {place_word}.\nOriginal objectives:\n{objectives}"
                    )
                    .chars()
                    .take(2_048)
                    .collect();
                    let brief = Brief {
                        label,
                        role: Role::Tester,
                        objective,
                        context: clip_judge_context(&objectives),
                        scope: group_scope.clone(),
                        allowed_tools: Vec::new(),
                        output_format: "Command results, short summary, and final line `verdict: accept` or `verdict: reject`".to_string(),
                        definition_of_done: "Final build and test shell check exits 0; end with `verdict: accept` or `verdict: reject`"
                            .to_string(),
                        dependency: Dependency::Dependent,
                        depends_on: group_impl_ids.clone(),
                        worktree: judge_worktree.clone(),
                    };
                    let _ = append_log(
                        &dir,
                        &format!(r#"{{"event":"enqueue","task":"{id}","role":"tester"}}"#),
                    );
                    run.tasks.push(new_task(id.clone(), brief));
                    judge_ids.push(id.clone());
                    added = true;
                    id
                };

                let existing_reviewer = run
                    .tasks
                    .iter()
                    .find(|task| {
                        task.brief.role == Role::Reviewer
                            && !matches!(task.status, TaskStatus::Failed | TaskStatus::Stopped)
                            && judge_matches_group(task, &group, &run)
                    })
                    .map(|task| task.id.clone());
                if let Some(id) = existing_reviewer {
                    judge_ids.push(id);
                } else {
                    let id = unique_id();
                    let label = auto_judge_label("Review", &label_hint, &mut used_labels);
                    let diff_word = match &key {
                        JudgeGroupKey::Shared => "workspace diff",
                        JudgeGroupKey::Named(_) | JudgeGroupKey::Isolated(_) => "branch diff",
                    };
                    let objective = format!(
                        "Review the {diff_word} for `{summary_titles}` against the original objectives and criteria.\nOriginal objectives:\n{objectives}"
                    )
                    .chars()
                    .take(2_048)
                    .collect();
                    let mut reviewer_deps = group_impl_ids;
                    reviewer_deps.push(tester_id);
                    let brief = Brief {
                        label,
                        role: Role::Reviewer,
                        objective,
                        context: clip_judge_context(&objectives),
                        scope: group_scope,
                        allowed_tools: Vec::new(),
                        output_format: "Review findings ending with `verdict: accept` or `verdict: reject`".to_string(),
                        definition_of_done: "Diff matches objective with no defects; end with `verdict: accept` or `verdict: reject`".to_string(),
                        dependency: Dependency::Dependent,
                        depends_on: reviewer_deps,
                        worktree: judge_worktree,
                    };
                    let _ = append_log(
                        &dir,
                        &format!(r#"{{"event":"enqueue","task":"{id}","role":"reviewer"}}"#),
                    );
                    run.tasks.push(new_task(id.clone(), brief));
                    judge_ids.push(id);
                    added = true;
                }
            }
            if added {
                save_run(&dir, &run)?;
            }
            (run_id, judge_ids)
        };
        if !judge_ids.is_empty() {
            self.start_ready(parent_id, &run_id).await?;
        }
        Ok(judge_ids)
    }
}

pub(super) fn auto_judge_label(
    prefix: &str,
    impl_label: &str,
    used: &mut HashSet<String>,
) -> String {
    let base: String = format!("{prefix} {impl_label}")
        .chars()
        .filter(|ch| !ch.is_control())
        .take(28)
        .collect();
    let trimmed = base.trim().to_string();
    let candidate = if trimmed.is_empty() {
        prefix.to_string()
    } else {
        trimmed
    };
    if used.insert(candidate.clone()) {
        return candidate;
    }
    for n in 2..=99 {
        let numbered: String = format!("{candidate} {n}").chars().take(32).collect();
        if used.insert(numbered.clone()) {
            return numbered;
        }
    }
    candidate
}

pub(super) fn mode_flag(mode: CoordinationMode) -> u8 {
    match mode {
        CoordinationMode::Single => SINGLE_MODE,
        CoordinationMode::Orchestrate => ORCHESTRATE_MODE,
    }
}

pub(super) fn find_record(records: &[AgentRecord], id: &str) -> Result<AgentRecord, &'static str> {
    records
        .iter()
        .find(|record| record.id == id)
        .cloned()
        .ok_or("agent not found")
}

pub(in super::super) fn validate_label(label: &str) -> Result<(), &'static str> {
    if label.is_empty()
        || label.trim() != label
        || label.chars().count() > 32
        || label.chars().any(char::is_control)
    {
        return Err("invalid agent label");
    }
    Ok(())
}

pub(in super::super) fn validate_prompt(prompt: &str) -> Result<(), &'static str> {
    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES || prompt.contains('\0') {
        return Err("invalid agent prompt");
    }
    Ok(())
}

pub(super) fn records_path(root: &Path, parent_id: &str) -> PathBuf {
    root.join(".agents").join(parent_id).join("records.json")
}

pub(super) fn load_records(root: &Path, parent_id: &str) -> Vec<AgentRecord> {
    let path = records_path(root, parent_id);
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(records) = serde_json::from_str::<Vec<AgentRecord>>(&text) else {
        return Vec::new();
    };
    records
}

pub(super) fn save_records(
    root: &Path,
    parent_id: &str,
    records: &[AgentRecord],
) -> Result<(), &'static str> {
    let path = records_path(root, parent_id);
    let Some(parent) = path.parent() else {
        return Err("agent store unavailable");
    };
    fs::create_dir_all(parent).map_err(|_| "agent store unavailable")?;
    let text = serde_json::to_string(records).map_err(|_| "agent store unavailable")?;
    let temp = path.with_file_name(format!(
        "records.json.tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    fs::write(&temp, text).map_err(|_| "agent store unavailable")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = fs::metadata(&temp) {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o600);
            let _ = fs::set_permissions(&temp, permissions);
        }
    }
    fs::rename(temp, path).map_err(|_| "agent store unavailable")
}

#[cfg(test)]
pub(in super::super) fn seed_records_for_test(
    root: &Path,
    parent_id: &str,
    records: &[AgentRecord],
) -> Result<(), &'static str> {
    save_records(root, parent_id, records)
}

pub(super) fn prune_records(records: &mut Vec<AgentRecord>) {
    while records.len() > MAX_RETAINED_AGENTS {
        let Some(index) = records.iter().position(|record| record.state.terminal()) else {
            break;
        };
        records.remove(index);
    }
}

pub(super) fn bounded(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

pub(super) fn timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    seconds.to_string()
}

pub(super) fn unique_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{nanos:x}{:x}", NEXT.fetch_add(1, Ordering::Relaxed))
}
