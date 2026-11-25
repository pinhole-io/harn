use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::job::{DispatchError, DispatchJob, MAX_JOBS};

const STORE_VERSION: u32 = 1;
const MAX_STORE_BYTES: u64 = 24 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
struct StoreFile {
    version: u32,
    jobs: Vec<DispatchJob>,
}

pub(super) struct JobStore {
    path: PathBuf,
}

impl JobStore {
    pub(super) fn new(root: &Path) -> Self {
        Self {
            path: root.join(".dispatcher").join("jobs.json"),
        }
    }

    pub(super) fn load(&self) -> Result<BTreeMap<String, DispatchJob>, DispatchError> {
        let metadata = match fs::metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new());
            }
            Err(_) => return Err(DispatchError::Store),
        };
        if metadata.len() > MAX_STORE_BYTES {
            return Err(DispatchError::Store);
        }
        let text = fs::read_to_string(&self.path).map_err(|_| DispatchError::Store)?;
        let stored: StoreFile = serde_json::from_str(&text).map_err(|_| DispatchError::Store)?;
        if stored.version != STORE_VERSION || stored.jobs.len() > MAX_JOBS {
            return Err(DispatchError::Store);
        }
        let mut jobs = BTreeMap::new();
        for job in stored.jobs {
            if !job.valid_stored() {
                return Err(DispatchError::Store);
            }
            let id = job.request.id.clone();
            if jobs.insert(id, job).is_some() {
                return Err(DispatchError::Store);
            }
        }
        Ok(jobs)
    }

    pub(super) fn save(&self, jobs: &BTreeMap<String, DispatchJob>) -> Result<(), DispatchError> {
        if jobs.len() > MAX_JOBS {
            return Err(DispatchError::Capacity);
        }
        let parent = self.path.parent().ok_or(DispatchError::Store)?;
        fs::create_dir_all(parent).map_err(|_| DispatchError::Store)?;
        set_directory_permissions(parent)?;
        let body = serde_json::to_vec(&StoreFile {
            version: STORE_VERSION,
            jobs: jobs.values().cloned().collect(),
        })
        .map_err(|_| DispatchError::Store)?;
        if body.len() as u64 > MAX_STORE_BYTES {
            return Err(DispatchError::Store);
        }
        let temp = unique_temp_path(&self.path);
        if let Err(error) = write_private(&temp, &body) {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        fs::rename(&temp, &self.path).map_err(|_| {
            let _ = fs::remove_file(&temp);
            DispatchError::Store
        })
    }
}

fn unique_temp_path(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!(".jobs-{}-{token}.tmp", std::process::id());
    match path.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

fn write_private(path: &Path, body: &[u8]) -> Result<(), DispatchError> {
    let mut file = open_private(path)?;
    file.write_all(body).map_err(|_| DispatchError::Store)?;
    file.sync_all().map_err(|_| DispatchError::Store)?;
    Ok(())
}

#[cfg(unix)]
fn open_private(path: &Path) -> Result<fs::File, DispatchError> {
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| DispatchError::Store)
}

#[cfg(not(unix))]
fn open_private(path: &Path) -> Result<fs::File, DispatchError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| DispatchError::Store)
}

#[cfg(unix)]
fn set_directory_permissions(path: &Path) -> Result<(), DispatchError> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|_| DispatchError::Store)
}

#[cfg(not(unix))]
fn set_directory_permissions(_path: &Path) -> Result<(), DispatchError> {
    Ok(())
}
