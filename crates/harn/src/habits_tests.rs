use super::*;

use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

fn scratch(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "harn-habits-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap_or_else(|error| panic!("{error:?}"));
    path
}

fn write_log(config: &Path, agent: &str, thread: &str, lines: &[&str]) {
    let path = config.join("logs").join(agent);
    fs::create_dir_all(&path).unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(path.join(format!("{thread}.jsonl")), lines.join("\n"))
        .unwrap_or_else(|error| panic!("{error:?}"));
}

#[test]
fn a_sample_skips_tool_lines_and_stops_at_the_cap() {
    let config = scratch("sample");
    let mut lines = Vec::new();
    lines.push(r#"{"seq":1,"kind":"tool","text":"TOOL_CANARY"}"#.to_string());
    for seq in 2..50 {
        lines.push(format!(
            r#"{{"seq":{seq},"kind":"user","text":"line {seq}"}}"#
        ));
    }
    write_log(
        &config,
        "cursor",
        "t1",
        &lines.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let (sample, next) = sample_user_lines(&config, &Watermark::default())
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(sample.len(), MAX_LINES);
    assert!(sample.iter().all(|line| line.text.starts_with("line ")));
    assert!(!sample.iter().any(|line| line.text.contains("TOOL_CANARY")));
    assert_eq!(
        next.files.get("cursor/t1").copied(),
        sample.last().map(|line| line.seq)
    );
    let (rest, _) = sample_user_lines(&config, &next).unwrap_or_else(|error| panic!("{error:?}"));
    assert!(!rest.is_empty());
    assert!(
        rest.iter()
            .all(|line| line.seq > sample.last().unwrap_or_else(|| panic!("missing value")).seq)
    );
    let _ = fs::remove_dir_all(&config);
}

#[test]
fn a_second_sample_does_not_reread_the_watermark() {
    let config = scratch("mark");
    write_log(
        &config,
        "harn",
        "t1",
        &[
            r#"{"seq":1,"kind":"user","text":"keep the tests small"}"#,
            r#"{"seq":2,"kind":"thinking","text":"THINK_CANARY"}"#,
            r#"{"seq":3,"kind":"user","text":"use the new command"}"#,
        ],
    );
    let mark = load_watermark(&config).unwrap_or_else(|error| panic!("{error:?}"));
    let (sample, next) =
        sample_user_lines(&config, &mark).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(sample.len(), 2);
    store_watermark(&config, &next).unwrap_or_else(|error| panic!("{error:?}"));
    let saved = load_watermark(&config).unwrap_or_else(|error| panic!("{error:?}"));
    let (again, _) = sample_user_lines(&config, &saved).unwrap_or_else(|error| panic!("{error:?}"));
    assert!(again.is_empty());
    let _ = fs::remove_dir_all(&config);
}

#[test]
fn accept_copies_the_skill_and_leaves_a_project_directory() {
    let home = scratch("home");
    let proposal = home.join("proposals").join("tidy-tests");
    let targets = [
        scratch("harn-skills"),
        scratch("cursor-skills"),
        scratch("claude-skills"),
        scratch("codex-skills"),
    ];
    let project = scratch("project-skills");
    store_skill(
        &home,
        "tidy-tests",
        "Keep the tests small.",
        "Run the nearest test before a wide suite.",
        &Evidence {
            agent: "cursor".to_string(),
            thread: "t1".to_string(),
            quote: "keep the tests small".to_string(),
        },
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    accept_skill(&proposal, &targets).unwrap_or_else(|error| panic!("{error:?}"));
    for target in &targets {
        let text = fs::read_to_string(target.join("tidy-tests").join("SKILL.md"))
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert!(text.contains("Run the nearest test before a wide suite."));
    }
    assert!(!project.join("tidy-tests").exists());
    let _ = fs::remove_dir_all(&home);
    for target in &targets {
        let _ = fs::remove_dir_all(target);
    }
    let _ = fs::remove_dir_all(&project);
}

#[test]
fn a_permission_call_is_rejected() {
    let home = scratch("behavior");
    let Err(error) = store_behavior(
        &home,
        "role-fix",
        "roles.lua",
        "harn.permissions({ preset = \"trusting\" })\n",
    ) else {
        panic!("an authority call was stored");
    };
    assert_eq!(error, "authority call is not a behavior edit");
    assert!(!home.join("proposals/role-fix/behavior/roles.lua").exists());
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn enable_writes_the_daily_file_and_disable_removes_it() {
    let config = scratch("daily");
    enable_daily(&config).unwrap_or_else(|error| panic!("{error:?}"));
    let text = fs::read_to_string(config.join("automations").join("habits.lua"))
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert!(text.contains("ctx:habits()"));
    assert!(text.contains("daily 08:00"));
    disable_daily(&config).unwrap_or_else(|error| panic!("{error:?}"));
    assert!(!config.join("automations").join("habits.lua").exists());
    let _ = fs::remove_dir_all(&config);
}
