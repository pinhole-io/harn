use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use harn_sandbox::{BackgroundProcess, ProcessSnapshot, ProcessStatus};
use tokio::sync::Mutex;

pub(crate) const MAX_PROCESSES: usize = 8;
const MAX_COMMAND_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub(crate) struct ProcessRegistry {
    entries: Arc<Mutex<HashMap<String, ProcessEntry>>>,
    next_id: Arc<std::sync::atomic::AtomicU64>,
    host_bins: harn_sandbox::HostBins,
}

struct ProcessEntry {
    command: String,
    process: BackgroundProcess,
}

impl ProcessRegistry {
    pub(crate) fn new(host_bins: harn_sandbox::HostBins) -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
            next_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            host_bins,
        }
    }

    pub(crate) async fn start(
        &self,
        root: &Path,
        command: &str,
    ) -> Result<(String, ProcessSnapshot), String> {
        validate_command(command)?;
        {
            let mut entries = self.entries.lock().await;
            purge_inactive(&mut entries);
            if entries.len() >= MAX_PROCESSES {
                return Err("process limit reached".to_string());
            }
        }
        let process = harn_sandbox::start_background(root, command, &self.host_bins).await?;
        let snapshot = process.snapshot();
        let mut entries = self.entries.lock().await;
        purge_inactive(&mut entries);
        if entries.len() >= MAX_PROCESSES {
            drop(entries);
            let _ = process.stop().await;
            return Err("process limit reached".to_string());
        }
        let id = self.new_id();
        entries.insert(
            id.clone(),
            ProcessEntry {
                command: command.to_string(),
                process,
            },
        );
        Ok((id, snapshot))
    }

    pub(crate) async fn stop(&self, id: &str) -> Result<ProcessSnapshot, String> {
        let process = {
            let entries = self.entries.lock().await;
            let Some(entry) = entries.get(id) else {
                return Err("unknown process".to_string());
            };
            entry.process.clone()
        };
        Ok(process.stop().await)
    }

    pub(crate) async fn restart(&self, root: &Path, id: &str) -> Result<ProcessSnapshot, String> {
        let (command, old) = {
            let entries = self.entries.lock().await;
            let Some(entry) = entries.get(id) else {
                return Err("unknown process".to_string());
            };
            (entry.command.clone(), entry.process.clone())
        };
        old.stop().await;
        let process = harn_sandbox::start_background(root, &command, &self.host_bins).await?;
        let snapshot = process.snapshot();
        let mut entries = self.entries.lock().await;
        let Some(entry) = entries.get_mut(id) else {
            drop(entries);
            let _ = process.stop().await;
            return Err("unknown process".to_string());
        };
        entry.process = process;
        Ok(snapshot)
    }

    pub(crate) async fn shutdown(&self) {
        let processes: Vec<BackgroundProcess> = {
            let mut entries = self.entries.lock().await;
            entries.drain().map(|(_, entry)| entry.process).collect()
        };
        for process in processes {
            let _ = process.stop().await;
        }
    }

    pub(crate) async fn status(&self, id: &str) -> Result<ProcessSnapshot, String> {
        let entries = self.entries.lock().await;
        let Some(entry) = entries.get(id) else {
            return Err("unknown process".to_string());
        };
        Ok(entry.process.snapshot())
    }

    pub(crate) async fn list(&self) -> Vec<(String, ProcessSnapshot)> {
        let entries = self.entries.lock().await;
        let mut processes: Vec<_> = entries
            .iter()
            .map(|(id, entry)| (id.clone(), entry.process.snapshot()))
            .collect();
        processes.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        processes
    }

    fn new_id(&self) -> String {
        let value = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        format!("p-{value}")
    }
}

fn purge_inactive(entries: &mut HashMap<String, ProcessEntry>) {
    entries.retain(|_, entry| {
        matches!(
            entry.process.snapshot().status,
            ProcessStatus::Running | ProcessStatus::Stopping
        )
    });
}

fn validate_command(command: &str) -> Result<(), String> {
    if command.is_empty() || command.contains('\0') {
        return Err("invalid command".to_string());
    }
    if command.len() > MAX_COMMAND_BYTES {
        return Err("command too large".to_string());
    }
    Ok(())
}
