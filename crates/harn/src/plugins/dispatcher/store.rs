use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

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
        let temp = self.path.with_extension("tmp");
        fs::write(&temp, body).map_err(|_| DispatchError::Store)?;
        set_file_permissions(&temp)?;
        fs::rename(temp, &self.path).map_err(|_| DispatchError::Store)
    }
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

#[cfg(unix)]
fn set_file_permissions(path: &Path) -> Result<(), DispatchError> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|_| DispatchError::Store)
}

#[cfg(not(unix))]
fn set_file_permissions(_path: &Path) -> Result<(), DispatchError> {
    Ok(())
}
