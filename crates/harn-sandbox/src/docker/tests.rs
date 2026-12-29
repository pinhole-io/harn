use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::*;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir() -> TempDir {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/harn-sandbox")
        .join(format!("harn-docker-{}-{n}", std::process::id()));
    match std::fs::create_dir_all(&path) {
        Ok(()) => TempDir(path),
        Err(err) => panic!("temp dir: {err}"),
    }
}

fn canonical(path: &Path) -> PathBuf {
    match path.canonicalize() {
        Ok(path) => path,
        Err(err) => panic!("canonical: {err}"),
    }
}

fn bins() -> HostBins {
    HostBins::docker()
}

fn planned(cwd: &Path, command: &str) -> Plan {
    match prepare(cwd, command, &bins()) {
        Ok(Some(plan)) => plan,
        Ok(None) => panic!("sandbox route for {command}"),
        Err(err) => panic!("refused {command}: {err}"),
    }
}

fn refused(cwd: &Path, command: &str) {
    match prepare(cwd, command, &bins()) {
        Ok(Some(_)) => panic!("planned {command}"),
        Ok(None) => panic!("sandbox route for {command}"),
        Err(err) => assert_eq!(err.to_string(), "docker command refused"),
    }
}

fn stays_sandboxed(cwd: &Path, command: &str, bins: &HostBins) {
    match prepare(cwd, command, bins) {
        Ok(None) => {}
        Ok(Some(_)) => panic!("planned {command}"),
        Err(err) => panic!("refused {command}: {err}"),
    }
}

#[test]
fn parse_accepts_docker_and_rejects_other_bins() {
    let parsed = match HostBins::parse(["docker"]) {
        Ok(bins) => bins,
        Err(err) => panic!("parse: {err}"),
    };
    assert!(parsed.allows("docker"));
    assert_eq!(parsed.names(), ["docker"]);
    assert!(HostBins::parse(std::iter::empty()).is_ok());
    assert_eq!(HostBins::parse(["sh"]), Err("invalid host bin"));
    assert_eq!(
        HostBins::parse(["docker", "docker"]),
        Err("invalid host bin")
    );
    assert!(!HostBins::none().allows("docker"));
}

#[test]
fn query_commands_keep_only_allowlisted_flags() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    let version = planned(&cwd, "docker version");
    assert_eq!(version.args, ["version"]);
    assert!(version.container.is_none());
    let ps = planned(&cwd, "docker ps -aq --format '{{.ID}}'");
    assert_eq!(ps.args, ["ps", "--all", "--quiet", "--format", "{{.ID}}"]);
    stays_sandboxed(&cwd, "docker ps && ls", &bins());
    stays_sandboxed(&cwd, "docker ps | head", &bins());
    stays_sandboxed(&cwd, "echo $(docker version)", &bins());
    stays_sandboxed(&cwd, "docker version", &HostBins::none());
}

#[test]
fn run_mounts_only_the_workspace() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    let plan = planned(&cwd, "docker run --user 1000 alpine echo hi");
    let name = plan.container.clone().unwrap_or_else(|| panic!("name"));
    assert_eq!(
        plan.args,
        vec![
            "run".to_string(),
            "--rm".to_string(),
            "--network=none".to_string(),
            "--cap-drop=ALL".to_string(),
            "--security-opt=no-new-privileges".to_string(),
            "--pids-limit=256".to_string(),
            "--memory=512m".to_string(),
            "--user".to_string(),
            host_user(),
            "--name".to_string(),
            name,
            "--workdir".to_string(),
            "/workspace".to_string(),
            "--mount".to_string(),
            format!("type=bind,src={},dst=/workspace", cwd.display()),
            "alpine".to_string(),
            "echo".to_string(),
            "hi".to_string(),
        ]
    );
    refused(&cwd, "docker run --privileged alpine");
    refused(&cwd, "docker run -v /:/host alpine");
    refused(&cwd, "docker run --mount type=bind,src=/,dst=/host alpine");
    refused(&cwd, "docker run --network=host alpine");
    refused(&cwd, "docker run --pid=host alpine");
    refused(&cwd, "docker run --cap-add SYS_ADMIN alpine");
    refused(&cwd, "docker run -d alpine");
    refused(&cwd, "docker exec alpine sh");
    refused(&cwd, "docker compose up");
    refused(&cwd, "docker --host unix:///var/run/docker.sock ps");
    refused(&cwd, "docker system prune");
    refused(&cwd, "docker run alpine rm -rf /");
    refused(&cwd, "docker run --entrypoint rm alpine -rf /");
    let _ = planned(&cwd, "docker run alpine rm -rf subdir");
}

#[test]
fn build_uses_the_workspace_and_rejects_outside_dockerfiles() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    let dockerfile = cwd.join("Dockerfile");
    if let Err(error) = std::fs::write(&dockerfile, "FROM alpine\n") {
        panic!("dockerfile: {error}");
    }
    let plan = planned(&cwd, "docker build -t app:latest -f Dockerfile .");
    assert_eq!(
        plan.args,
        vec![
            "build".to_string(),
            "--network=none".to_string(),
            "--tag".to_string(),
            "app:latest".to_string(),
            "--file".to_string(),
            dockerfile.display().to_string(),
            cwd.display().to_string(),
        ]
    );
    refused(&cwd, "docker build -f /etc/passwd .");
    refused(&cwd, "docker build -f ../Dockerfile .");
    refused(&cwd, "docker build https://example.com/image.git");
    refused(&cwd, "docker build --secret id=ssh,src=/tmp/key .");
    refused(&cwd, "docker build --network=host .");
    if let Err(error) = std::os::unix::fs::symlink("/etc/passwd", cwd.join("linked")) {
        panic!("symlink: {error}");
    }
    refused(&cwd, "docker build -f linked .");
}

#[test]
fn a_comma_in_the_workspace_cannot_change_the_mount() {
    let parent = temp_dir();
    let cwd = parent.0.join("a,b");
    if let Err(error) = std::fs::create_dir(&cwd) {
        panic!("dir: {error}");
    }
    let cwd = canonical(&cwd);
    match prepare(&cwd, "docker run alpine", &bins()) {
        Ok(_) => panic!("comma workspace was mounted"),
        Err(err) => assert_eq!(err.to_string(), "invalid path"),
    }
}

fn write_script(path: &Path, body: &str) {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o755);
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(err) => panic!("script: {err}"),
    };
    use std::io::Write;
    if let Err(error) = file.write_all(body.as_bytes()) {
        panic!("write script: {error}");
    }
    if let Err(error) = file.sync_all() {
        panic!("sync script: {error}");
    }
}

#[tokio::test]
async fn execute_uses_a_clean_environment() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    let program = dir.0.join("docker");
    write_script(
        &program,
        "#!/bin/sh\nprintf '%s\\n' \"$@\"\nprintf 'config=%s\\n' \"$DOCKER_CONFIG\"\nprintf 'mode=%s\\n' \"$(stat -c %a \"$DOCKER_CONFIG\")\"\nif [ -n \"${HOME+x}\" ]; then printf 'home-set\\n'; fi\n",
    );
    let plan = planned(&cwd, "docker version");
    let output = match execute(
        &cwd,
        &plan,
        &program,
        Limits {
            timeout: Duration::from_secs(5),
            max_output: 4096,
        },
    )
    .await
    {
        Ok(output) => output,
        Err(err) => panic!("execute: {err}"),
    };
    assert_eq!(output.exit_code, 0);
    assert!(output.stdout.starts_with("version\n"), "{}", output.stdout);
    assert!(output.stdout.contains("config=/"), "{}", output.stdout);
    assert!(output.stdout.contains("mode=700\n"), "{}", output.stdout);
    assert!(!output.stdout.contains("home-set"));
}

#[tokio::test]
async fn execute_stops_when_output_exceeds_the_cap() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    let program = dir.0.join("docker");
    write_script(&program, "#!/bin/sh\nprintf '0123456789'\n");
    let plan = planned(&cwd, "docker version");
    let err = match execute(
        &cwd,
        &plan,
        &program,
        Limits {
            timeout: Duration::from_secs(5),
            max_output: 4,
        },
    )
    .await
    {
        Ok(_) => panic!("output was not capped"),
        Err(err) => err,
    };
    assert_eq!(err.to_string(), "output too large");
}

#[tokio::test]
async fn execute_times_out_and_cleans_up_a_run_container() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    let program = dir.0.join("docker");
    let marker = dir.0.join("cleaned");
    write_script(
        &program,
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n  kill|rm) printf cleaned >> '{}'; exit 0 ;;\nesac\nexec sleep 30\n",
            marker.display()
        ),
    );
    let plan = planned(&cwd, "docker run alpine sleep 30");
    let err = match execute(
        &cwd,
        &plan,
        &program,
        Limits {
            timeout: Duration::from_millis(200),
            max_output: 4096,
        },
    )
    .await
    {
        Ok(_) => panic!("run did not time out"),
        Err(err) => err,
    };
    assert_eq!(err.to_string(), "timed out");
    let mut text = String::new();
    for _ in 0..50 {
        text = std::fs::read_to_string(&marker).unwrap_or_default();
        if text.matches("cleaned").count() >= 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        text.matches("cleaned").count() >= 2,
        "cleanup marker: {text}"
    );
}
