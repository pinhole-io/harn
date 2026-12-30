//! Shared lifetime for a server that `harn acp` starts.
//!
//! Each ACP client holds a shared lock on one lease file. The server stops
//! when it can take the exclusive lock, which means every client is gone.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

const POLL: Duration = Duration::from_millis(250);
const O_NOFOLLOW: i32 = 0x20000;

/// One ACP client's hold on the shared server.
pub(crate) struct ClientLease {
    _file: File,
}

/// Exclusive hold that the server keeps while it stops.
pub(crate) struct IdleLease {
    _file: File,
}

pub(crate) fn lease_path(port: u16) -> PathBuf {
    super::auth::harn_home().join(format!("acp-lease-{port}.lock"))
}

pub(crate) fn start_path(port: u16) -> PathBuf {
    super::auth::harn_home().join(format!("acp-start-{port}.lock"))
}

fn open_lock(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(path)
}

async fn acquire(
    path: &Path,
    wait: Duration,
    lock: fn(&File) -> Result<(), TryLockError>,
) -> io::Result<File> {
    let file = open_lock(path)?;
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match lock(&file) {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "lease is busy"));
            }
            Err(TryLockError::Error(err)) => return Err(err),
        }
    }
}

impl ClientLease {
    /// Join the shared lease. Waits while a stopping server holds it.
    pub(crate) async fn join(path: &Path, wait: Duration) -> io::Result<Self> {
        let file = acquire(path, wait, File::try_lock_shared).await?;
        Ok(Self { _file: file })
    }
}

/// Let one ACP client at a time probe and start the server.
pub(crate) async fn start_guard(path: &Path, wait: Duration) -> io::Result<File> {
    acquire(path, wait, File::try_lock).await
}

/// Wait until no client holds the lease, then keep the exclusive lock.
pub(crate) async fn wait_for_idle(path: &Path) -> io::Result<IdleLease> {
    let file = open_lock(path)?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(IdleLease { _file: file }),
            Err(TryLockError::WouldBlock) => tokio::time::sleep(POLL).await,
            Err(TryLockError::Error(err)) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_lease(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("harn-lease-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("lease.lock");
        (dir, path)
    }

    #[tokio::test]
    async fn lease_stays_held_until_the_last_client_leaves() {
        let (dir, path) = temp_lease("last");
        let wait = Duration::from_secs(1);
        let first = ClientLease::join(&path, wait)
            .await
            .unwrap_or_else(|err| panic!("first: {err}"));
        let second = ClientLease::join(&path, wait)
            .await
            .unwrap_or_else(|err| panic!("second: {err}"));
        drop(first);
        assert!(
            tokio::time::timeout(Duration::from_millis(400), wait_for_idle(&path))
                .await
                .is_err()
        );
        drop(second);
        let idle = tokio::time::timeout(wait, wait_for_idle(&path))
            .await
            .unwrap_or_else(|err| panic!("idle: {err}"))
            .unwrap_or_else(|err| panic!("idle: {err}"));
        let blocked = ClientLease::join(&path, Duration::from_millis(100)).await;
        assert!(matches!(blocked, Err(err) if err.kind() == io::ErrorKind::TimedOut));
        drop(idle);
        assert!(ClientLease::join(&path, wait).await.is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn lease_refuses_a_symlink() {
        let (dir, path) = temp_lease("link");
        std::fs::create_dir_all(&dir).unwrap_or_else(|err| panic!("dir: {err}"));
        let target = dir.join("target");
        std::fs::write(&target, b"").unwrap_or_else(|err| panic!("target: {err}"));
        std::os::unix::fs::symlink(&target, &path).unwrap_or_else(|err| panic!("link: {err}"));
        assert!(
            ClientLease::join(&path, Duration::from_millis(50))
                .await
                .is_err()
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
