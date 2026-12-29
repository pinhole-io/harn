use super::name::child_path;
use super::*;

pub(super) struct ContainerCleanup {
    pub(super) program: PathBuf,
    pub(super) cwd: PathBuf,
    pub(super) config: PathBuf,
    pub(super) name: Option<String>,
}

impl Drop for ContainerCleanup {
    fn drop(&mut self) {
        let Some(name) = self.name.take() else {
            return;
        };
        let _ = std::process::Command::new(&self.program)
            .args(["rm", "-f", &name])
            .current_dir(&self.cwd)
            .env_clear()
            .env("PATH", child_path())
            .env("DOCKER_CONFIG", &self.config)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

pub(super) struct ConfigDir(pub(super) PathBuf);

impl ConfigDir {
    pub(super) fn create() -> Result<Self, SandboxError> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("harn-docker-{}-{nanos}-{n}", std::process::id()));
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .create(&path)
            .map_err(|_| SandboxError::DockerFailed)?;
        Ok(Self(path))
    }
}

impl Drop for ConfigDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
