use super::*;

pub(super) fn route_implementers(run: &SwarmRun, wave_ids: &[String]) -> &'static str {
    let mut has_pending = false;
    let mut has_awaiting = false;
    let mut has_verified = false;
    for task in &run.tasks {
        if !wave_ids.contains(&task.id) || !task.brief.role.spec().awaits_verify {
            continue;
        }
        match task.status {
            TaskStatus::Pending | TaskStatus::Running => has_pending = true,
            TaskStatus::AwaitingVerify => has_awaiting = true,
            TaskStatus::Verified => has_verified = true,
            TaskStatus::Failed | TaskStatus::Stopped => {}
        }
    }
    if has_awaiting {
        "verify_wave"
    } else if has_pending {
        "repair_wave"
    } else if has_verified {
        "integrate"
    } else {
        "lead"
    }
}

pub(super) fn route_after_verify(run: &SwarmRun, wave_ids: &[String]) -> &'static str {
    let mut has_repair = false;
    let mut has_verified = false;
    for task in &run.tasks {
        if !wave_ids.contains(&task.id) || !task.brief.role.spec().awaits_verify {
            continue;
        }
        match task.status {
            TaskStatus::Running => has_repair = true,
            TaskStatus::Pending if task.retries > 0 && super::super::swarm::deps_met(run, task) => {
                has_repair = true;
            }
            TaskStatus::Verified => has_verified = true,
            TaskStatus::Pending
            | TaskStatus::AwaitingVerify
            | TaskStatus::Failed
            | TaskStatus::Stopped => {}
        }
    }
    if has_repair {
        "repair_wave"
    } else if has_verified {
        "integrate"
    } else {
        "lead"
    }
}
