use super::*;

fn project(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("harn-lua-perm-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap_or_else(|error| panic!("project: {error:?}"));
    path
}

fn judge(
    perms: &Permissions,
    tool: &str,
    command: Option<&str>,
    paths: &[PathBuf],
    root: &Path,
) -> Verdict {
    perms.verdict(&Query {
        tool,
        command,
        paths,
        project: root,
        config_dir: None,
        resource: command.unwrap_or("tool://default"),
    })
}

#[test]
fn balanced_preset_allows_cargo_and_denies_rm() {
    let spec = PermissionSpec::preset("balanced").unwrap_or_else(|error| panic!("{error:?}"));
    let perms = Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}"));
    let root = project("balanced");
    assert_eq!(
        judge(&perms, "shell", Some("cargo test --lib"), &[], &root),
        Verdict::Allow
    );
    assert_eq!(
        judge(&perms, "shell", Some("rm -rf /tmp/x"), &[], &root),
        Verdict::Deny
    );
    assert_eq!(
        judge(&perms, "shell", Some("cargo test && rm -rf /"), &[], &root),
        Verdict::Deny
    );
    assert_eq!(
        judge(&perms, "shell", Some("echo hello"), &[], &root),
        Verdict::Ask
    );
    let inside = [root.join("src/main.rs")];
    assert_eq!(judge(&perms, "write", None, &inside, &root), Verdict::Allow);
    let outside = [PathBuf::from("/etc/passwd")];
    assert_eq!(judge(&perms, "write", None, &outside, &root), Verdict::Ask);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_symlink_outside_the_project_is_not_inside() {
    let spec = PermissionSpec::preset("balanced").unwrap_or_else(|error| panic!("{error:?}"));
    let perms = Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}"));
    let root = project("symlink");
    let outside = project("symlink-out");
    let link = root.join("link");
    std::os::unix::fs::symlink(&outside, &link).unwrap_or_else(|error| panic!("{error:?}"));
    let paths = [link.join("secret")];
    assert_eq!(judge(&perms, "write", None, &paths, &root), Verdict::Ask);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn a_config_path_is_outside_the_allow() {
    let spec = PermissionSpec::preset("balanced").unwrap_or_else(|error| panic!("{error:?}"));
    let perms = Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}"));
    let root = project("config");
    let config = root.join("lua");
    std::fs::create_dir_all(&config).unwrap_or_else(|error| panic!("{error:?}"));
    let paths = [config.join("config.lua")];
    let verdict = perms.verdict(&Query {
        tool: "write",
        command: None,
        paths: &paths,
        project: &root,
        config_dir: Some(&config),
        resource: "config.lua",
    });
    assert_eq!(verdict, Verdict::Ask);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_package_allow_does_not_lift_a_user_deny() {
    let user = Permissions::compile(&PermissionSpec {
        configured: true,
        fallback: Outcome::Ask,
        preset: Preset::None,
        rules: vec![RuleSpec {
            tool: "shell".to_string(),
            command: Some("rm %-rf".to_string()),
            resource: None,
            place: None,
            outcome: Outcome::Deny,
        }],
    })
    .unwrap_or_else(|error| panic!("{error:?}"));
    let package = match PermissionSpec::preset("trusting") {
        Ok(spec) => Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}")),
        Err(error) => panic!("{error:?}"),
    };
    let root = project("tighten");
    let perms = user.tighten(package);
    assert_eq!(
        judge(&perms, "shell", Some("rm -rf /tmp"), &[], &root),
        Verdict::Deny
    );
    assert_eq!(judge(&perms, "read", None, &[], &root), Verdict::Ask);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn compile_rejects_too_many_rules_and_long_fields() {
    let mut spec = PermissionSpec {
        configured: true,
        fallback: Outcome::Ask,
        preset: Preset::None,
        rules: (0..64).map(|_| rule("shell", Outcome::Ask)).collect(),
    };
    match Permissions::compile(&spec) {
        Ok(_) => {}
        Err(error) => panic!("64 rules: {error:?}"),
    }
    spec.rules.push(rule("shell", Outcome::Ask));
    assert!(Permissions::compile(&spec).is_err());

    spec.rules = vec![RuleSpec {
        tool: "t".repeat(64),
        command: None,
        resource: Some("r".repeat(512)),
        place: None,
        outcome: Outcome::Ask,
    }];
    match Permissions::compile(&spec) {
        Ok(_) => {}
        Err(error) => panic!("max field length: {error:?}"),
    }
    spec.rules[0].tool = "t".repeat(65);
    assert!(Permissions::compile(&spec).is_err());
    spec.rules[0].tool = String::new();
    assert!(Permissions::compile(&spec).is_err());
    spec.rules[0].tool = "shell".to_string();
    spec.rules[0].resource = Some(String::new());
    assert!(Permissions::compile(&spec).is_err());
    spec.rules[0].resource = Some("r".repeat(513));
    assert!(Permissions::compile(&spec).is_err());
    spec.rules[0].resource = None;
    spec.rules[0].command = Some("c".repeat(256));
    match Permissions::compile(&spec) {
        Ok(_) => {}
        Err(error) => panic!("max pattern: {error:?}"),
    }
    spec.rules[0].command = Some("c".repeat(257));
    assert!(Permissions::compile(&spec).is_err());
}

#[test]
fn spec_and_active_follow_the_layers() {
    let user = compile_rules(vec![rule("read", Outcome::Allow)]);
    assert!(user.active());
    assert_eq!(user.spec().rules.len(), 1);
    assert_eq!(user.spec().rules[0].tool, "read");
    let package = compile_rules(vec![rule("write", Outcome::Deny)]);
    let tightened = Permissions::unconfigured().tighten(package);
    assert!(tightened.active());
    assert!(!tightened.spec().configured);
    assert!(!Permissions::unconfigured().active());
}

#[test]
fn tool_groups_resources_and_cargo_tasks_match() {
    let root = project("groups");
    let read = compile_rules(vec![rule("read", Outcome::Allow)]);
    assert_eq!(judge(&read, "ls", None, &[], &root), Verdict::Allow);
    assert_eq!(judge(&read, "grep", None, &[], &root), Verdict::Allow);
    let fetch = compile_rules(vec![rule("fetch", Outcome::Allow)]);
    assert_eq!(judge(&fetch, "fetch", None, &[], &root), Verdict::Allow);
    assert_eq!(tool_group("ls"), "read");
    assert_eq!(tool_group("grep"), "read");
    assert_eq!(tool_group("fetch"), "fetch");
    assert_eq!(tool_group("write"), "edit");
    assert_eq!(tool_group("shell"), "execute");

    let resource = Permissions::compile(&PermissionSpec {
        configured: true,
        fallback: Outcome::Ask,
        preset: Preset::None,
        rules: vec![RuleSpec {
            tool: "read".to_string(),
            command: None,
            resource: Some("docs/**".to_string()),
            place: None,
            outcome: Outcome::Allow,
        }],
    })
    .unwrap_or_else(|error| panic!("{error:?}"));
    let query = |value: &'static str| {
        resource.verdict(&Query {
            tool: "read",
            command: None,
            paths: &[],
            project: &root,
            config_dir: None,
            resource: value,
        })
    };
    assert_eq!(query("docs"), Verdict::Allow);
    assert_eq!(query("docs/readme"), Verdict::Allow);
    assert_eq!(query("docsx"), Verdict::Ask);
    let star = Permissions::compile(&PermissionSpec {
        configured: true,
        fallback: Outcome::Ask,
        preset: Preset::None,
        rules: vec![RuleSpec {
            tool: "read".to_string(),
            command: None,
            resource: Some("*".to_string()),
            place: None,
            outcome: Outcome::Allow,
        }],
    })
    .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(
        star.verdict(&Query {
            tool: "read",
            command: None,
            paths: &[],
            project: &root,
            config_dir: None,
            resource: "any",
        }),
        Verdict::Allow
    );
    let exact = Permissions::compile(&PermissionSpec {
        configured: true,
        fallback: Outcome::Ask,
        preset: Preset::None,
        rules: vec![RuleSpec {
            tool: "read".to_string(),
            command: None,
            resource: Some("docs/readme".to_string()),
            place: None,
            outcome: Outcome::Allow,
        }],
    })
    .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(
        exact.verdict(&Query {
            tool: "read",
            command: None,
            paths: &[],
            project: &root,
            config_dir: None,
            resource: "docs/readme",
        }),
        Verdict::Allow
    );
    assert_eq!(
        exact.verdict(&Query {
            tool: "read",
            command: None,
            paths: &[],
            project: &root,
            config_dir: None,
            resource: "docs/other",
        }),
        Verdict::Ask
    );

    let balanced = Permissions::compile(
        &PermissionSpec::preset("balanced").unwrap_or_else(|error| panic!("{error:?}")),
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(
        judge(&balanced, "shell", Some("cargo test"), &[], &root),
        Verdict::Allow
    );
    assert_eq!(
        judge(
            &balanced,
            "shell",
            Some("cargo test && echo hi"),
            &[],
            &root
        ),
        Verdict::Ask
    );
    assert_eq!(
        judge(&balanced, "shell", Some("git test"), &[], &root),
        Verdict::Ask
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_workspace_path_stays_inside_when_the_config_dir_is_missing() {
    let spec = PermissionSpec::preset("balanced").unwrap_or_else(|error| panic!("{error:?}"));
    let perms = Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}"));
    let root = project("missing-config");
    let config = root.join("missing-lua");
    let inside = [root.join("src/main.rs")];
    let verdict = perms.verdict(&Query {
        tool: "write",
        command: None,
        paths: &inside,
        project: &root,
        config_dir: Some(&config),
        resource: "src/main.rs",
    });
    assert_eq!(verdict, Verdict::Allow);
    let config_paths = [config.join("config.lua")];
    let config_verdict = perms.verdict(&Query {
        tool: "write",
        command: None,
        paths: &config_paths,
        project: &root,
        config_dir: Some(&config),
        resource: "config.lua",
    });
    assert_eq!(config_verdict, Verdict::Ask);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn parse_place_accepts_workspace_only() {
    assert_eq!(
        parse_place(Some("workspace"), None).unwrap_or_else(|error| panic!("{error:?}")),
        Some(Place::Inside)
    );
    assert_eq!(
        parse_place(None, Some("workspace")).unwrap_or_else(|error| panic!("{error:?}")),
        Some(Place::Outside)
    );
    assert_eq!(
        parse_place(None, None).unwrap_or_else(|error| panic!("{error:?}")),
        None
    );
    assert!(parse_place(Some("workspace"), Some("workspace")).is_err());
    assert!(parse_place(Some("home"), None).is_err());
}

#[test]
fn an_unconfigured_spec_has_no_verdict() {
    let perms = Permissions::default();
    let root = project("empty");
    assert_eq!(
        judge(&perms, "shell", Some("echo"), &[], &root),
        Verdict::None
    );
    let _ = std::fs::remove_dir_all(&root);
}

fn rank(verdict: Verdict) -> u8 {
    match verdict {
        Verdict::None => 0,
        Verdict::Allow => 1,
        Verdict::Ask => 2,
        Verdict::Deny => 3,
    }
}

fn compile_rules(rules: Vec<RuleSpec>) -> Permissions {
    Permissions::compile(&PermissionSpec {
        configured: true,
        fallback: Outcome::Ask,
        preset: Preset::None,
        rules,
    })
    .unwrap_or_else(|error| panic!("{error:?}"))
}

fn rule(tool: &str, outcome: Outcome) -> RuleSpec {
    RuleSpec {
        tool: tool.to_string(),
        command: None,
        resource: None,
        place: None,
        outcome,
    }
}

proptest::proptest! {
    #[test]
    fn rule_order_does_not_change_the_verdict(
        first in proptest::sample::select(&[Outcome::Allow, Outcome::Ask, Outcome::Deny]),
        second in proptest::sample::select(&[Outcome::Allow, Outcome::Ask, Outcome::Deny]),
    ) {
        let root = project("order");
        let forward = compile_rules(vec![rule("shell", first), rule("shell", second)]);
        let reverse = compile_rules(vec![rule("shell", second), rule("shell", first)]);
        proptest::prop_assert_eq!(
            judge(&forward, "shell", Some("echo"), &[], &root),
            judge(&reverse, "shell", Some("echo"), &[], &root)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_matching_deny_always_denies(
        other in proptest::sample::select(&[Outcome::Allow, Outcome::Ask, Outcome::Deny]),
        deny_first in proptest::prelude::any::<bool>(),
    ) {
        let root = project("deny");
        let deny = rule("shell", Outcome::Deny);
        let extra = rule("shell", other);
        let rules = if deny_first {
            vec![deny, extra]
        } else {
            vec![extra, deny]
        };
        let perms = compile_rules(rules);
        proptest::prop_assert_eq!(
            judge(&perms, "shell", Some("echo"), &[], &root),
            Verdict::Deny
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn tighten_never_weakens_the_user_verdict(
        user_outcome in proptest::sample::select(&[Outcome::Allow, Outcome::Ask, Outcome::Deny]),
        package_outcome in proptest::sample::select(&[Outcome::Allow, Outcome::Ask, Outcome::Deny]),
    ) {
        let root = project("tighten-prop");
        let user = compile_rules(vec![rule("read", user_outcome)]);
        let package = compile_rules(vec![rule("read", package_outcome)]);
        let user_verdict = judge(&user, "read", None, &[], &root);
        let tightened = user.tighten(package);
        let tight_verdict = judge(&tightened, "read", None, &[], &root);
        proptest::prop_assert!(rank(tight_verdict) >= rank(user_verdict));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_path_outside_the_project_or_inside_config_is_not_inside(
        name in "[a-z]{1,8}",
    ) {
        let spec = PermissionSpec {
            configured: true,
            fallback: Outcome::Ask,
            preset: Preset::None,
            rules: vec![RuleSpec {
                tool: "write".to_string(),
                command: None,
                resource: None,
                place: Some(Place::Inside),
                outcome: Outcome::Allow,
            }],
        };
        let perms = Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}"));
        let root = project("inside");
        let config = root.join("lua");
        std::fs::create_dir_all(&config).unwrap_or_else(|error| panic!("{error:?}"));
        let outside = [PathBuf::from(format!("/tmp/harn-lua-out-{name}"))];
        let outside_verdict = perms.verdict(&Query {
            tool: "write",
            command: None,
            paths: &outside,
            project: &root,
            config_dir: Some(&config),
            resource: "outside",
        });
        proptest::prop_assert_ne!(outside_verdict, Verdict::Allow);
        let config_paths = [config.join(format!("{name}.lua"))];
        let config_verdict = perms.verdict(&Query {
            tool: "write",
            command: None,
            paths: &config_paths,
            project: &root,
            config_dir: Some(&config),
            resource: "config",
        });
        proptest::prop_assert_ne!(config_verdict, Verdict::Allow);
        let _ = std::fs::remove_dir_all(&root);
    }
}
