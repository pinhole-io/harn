use super::*;

#[tokio::test]
async fn read_tools_are_allowed_by_default() {
    let policy = ApprovalPolicy::safe(Path::new("."));
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check("read", &serde_json::json!({"path": "note.txt"}))
            .await,
        Ok(())
    );
    assert_eq!(
        gate.check("plan", &serde_json::json!({"action": "list"}))
            .await,
        Ok(())
    );
}

#[tokio::test]
async fn unattended_mutations_fail_closed() {
    let policy = ApprovalPolicy::safe(Path::new("."));
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check(
            "write",
            &serde_json::json!({"path": "note.txt", "content": "x"})
        )
        .await,
        Err("tool requires approval")
    );
    assert_eq!(
        gate.check(
            "apply_patch",
            &serde_json::json!({
                "patch": "*** Begin Patch\n*** Update File: note.txt\n@@\n-a\n+b\n*** End Patch\n"
            })
        )
        .await,
        Err("tool requires approval")
    );
}

#[tokio::test]
async fn apply_patch_deny_on_one_path_blocks_the_call() {
    let deny = Rule {
        tool: "apply_patch".to_string(),
        resource: "secret.txt".to_string(),
        decision: PolicyDecision::Deny,
    };
    let policy = ApprovalPolicy::with_rules(Path::new("."), vec![deny]);
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check(
            "apply_patch",
            &serde_json::json!({
                "patch": "*** Begin Patch\n*** Update File: note.txt\n@@\n-a\n+b\n*** Update File: secret.txt\n@@\n-x\n+y\n*** End Patch\n"
            })
        )
        .await,
        Err("tool denied by policy")
    );
}

#[tokio::test]
async fn skipped_approvals_allow_unattended_mutations_and_override_deny() {
    let deny = Rule {
        tool: "*".to_string(),
        resource: "*".to_string(),
        decision: PolicyDecision::Deny,
    };
    let policy = ApprovalPolicy::with_rules(Path::new("."), vec![deny]).skipping_approvals();
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check(
            "write",
            &serde_json::json!({"path": "note.txt", "content": "x"})
        )
        .await,
        Ok(())
    );
    assert_eq!(
        gate.check("shell", &serde_json::json!({"command": "ls"}))
            .await,
        Ok(())
    );
}

#[tokio::test]
async fn plugin_can_prevent_skipped_approval_bypass() {
    let deny = Rule {
        tool: "fake_addon_tool".to_string(),
        resource: "addon://network".to_string(),
        decision: PolicyDecision::Deny,
    };
    let policy = ApprovalPolicy::with_rules(Path::new("."), vec![deny]).skipping_approvals();
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check_with_policy(
            "fake_addon_tool",
            &serde_json::json!({"secret": "marker"}),
            Some("addon://network"),
            Some("This fake tool can access the network."),
            false,
            false,
        )
        .await,
        Err("tool denied by policy")
    );
}

#[tokio::test]
async fn unattended_plugin_call_accepts_an_exact_rule() {
    let allow = Rule {
        tool: "activate_addon".to_string(),
        resource: "addon://enabled".to_string(),
        decision: PolicyDecision::Allow,
    };
    let policy = ApprovalPolicy::with_rules(Path::new("."), vec![allow]);
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check_with_policy(
            "activate_addon",
            &serde_json::json!({}),
            Some("addon://enabled"),
            None,
            false,
            true,
        )
        .await,
        Ok(())
    );
}

#[tokio::test]
async fn unattended_plugin_call_rejects_a_wildcard_allow_rule() {
    let allow = Rule {
        tool: "*".to_string(),
        resource: "*".to_string(),
        decision: PolicyDecision::Allow,
    };
    let policy = ApprovalPolicy::with_rules(Path::new("."), vec![allow]);
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check_with_policy(
            "activate_addon",
            &serde_json::json!({}),
            Some("addon://enabled"),
            None,
            false,
            true,
        )
        .await,
        Err("tool requires approval")
    );
}

#[tokio::test]
async fn credential_resource_rejects_a_wildcard_allow_rule() {
    let allow = Rule {
        tool: "*".to_string(),
        resource: "*".to_string(),
        decision: PolicyDecision::Allow,
    };
    let policy = ApprovalPolicy::with_rules(Path::new("."), vec![allow]);
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check_with_policy(
            "agentic_crawl",
            &serde_json::json!({"credential": "github"}),
            Some("credential://github/https://github.com"),
            None,
            false,
            false,
        )
        .await,
        Err("tool requires approval")
    );
}

#[tokio::test]
async fn destructive_shell_rejects_a_wildcard_allow_rule() {
    let allow = Rule {
        tool: "shell".to_string(),
        resource: "*".to_string(),
        decision: PolicyDecision::Allow,
    };
    let policy = ApprovalPolicy::with_rules(Path::new("."), vec![allow]);
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check_with_policy(
            "shell",
            &serde_json::json!({"command": "rm file.txt"}),
            Some("destructive://rm file.txt"),
            None,
            true,
            false,
        )
        .await,
        Err("tool requires approval")
    );
}

#[tokio::test]
async fn destructive_shell_accepts_an_exact_allow_rule() {
    let allow = Rule {
        tool: "shell".to_string(),
        resource: "destructive://rm file.txt".to_string(),
        decision: PolicyDecision::Allow,
    };
    let policy = ApprovalPolicy::with_rules(Path::new("."), vec![allow]);
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check_with_policy(
            "shell",
            &serde_json::json!({"command": "rm file.txt"}),
            Some("destructive://rm file.txt"),
            None,
            true,
            false,
        )
        .await,
        Ok(())
    );
}

#[tokio::test]
async fn skip_approvals_also_skips_destructive_shell() {
    let policy = ApprovalPolicy::with_rules(Path::new("."), Vec::new()).skipping_approvals();
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check_with_policy(
            "shell",
            &serde_json::json!({"command": "rm file.txt"}),
            Some("destructive://rm file.txt"),
            None,
            true,
            false,
        )
        .await,
        Ok(())
    );
}

#[test]
fn trailing_resource_prefix_matches_only_that_tree() {
    let rule = Rule {
        tool: "write".to_string(),
        resource: "/workspace/**".to_string(),
        decision: PolicyDecision::Deny,
    };
    assert!(matches_rule(
        &rule,
        &Capability {
            tool: "write".to_string(),
            resource: "/workspace/note.txt".to_string(),
        }
    ));
    assert!(!matches_rule(
        &rule,
        &Capability {
            tool: "write".to_string(),
            resource: "/other/note.txt".to_string(),
        }
    ));
}

fn trusting() -> harn_lua::Permissions {
    let spec = match harn_lua::PermissionSpec::preset("trusting") {
        Ok(spec) => spec,
        Err(error) => panic!("{error:?}"),
    };
    match harn_lua::Permissions::compile(&spec) {
        Ok(permissions) => permissions,
        Err(error) => panic!("{error:?}"),
    }
}

#[tokio::test]
async fn lua_trusting_preset_cannot_allow_an_exact_resource() {
    let policy = ApprovalPolicy::with_rules(Path::new("."), Vec::new())
        .with_lua(Arc::new(std::sync::RwLock::new(trusting())), None);
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    for resource in [
        "destructive://rm file.txt",
        "credential://github/https://github.com",
        "client://fs/read",
        "mcp://server/tool",
    ] {
        assert_eq!(
            gate.check_with_policy(
                "shell",
                &serde_json::json!({"command": "true"}),
                Some(resource),
                None,
                true,
                false,
            )
            .await,
            Err("tool requires approval"),
            "{resource}"
        );
    }
}

#[tokio::test]
async fn lua_deny_beats_skip_approvals() {
    let mut spec = match harn_lua::PermissionSpec::preset("trusting") {
        Ok(spec) => spec,
        Err(error) => panic!("{error:?}"),
    };
    spec.rules.push(harn_lua::RuleSpec {
        tool: "shell".to_string(),
        command: Some("rm %-rf".to_string()),
        resource: None,
        place: None,
        outcome: harn_lua::Outcome::Deny,
    });
    let permissions = match harn_lua::Permissions::compile(&spec) {
        Ok(permissions) => permissions,
        Err(error) => panic!("{error:?}"),
    };
    let policy = ApprovalPolicy::with_rules(Path::new("."), Vec::new())
        .skipping_approvals()
        .with_lua(Arc::new(std::sync::RwLock::new(permissions)), None);
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    assert_eq!(
        gate.check_with_policy(
            "shell",
            &serde_json::json!({"command": "rm -rf /tmp/x"}),
            Some("command://rm -rf /tmp/x"),
            None,
            true,
            false,
        )
        .await,
        Err("tool denied by policy")
    );
}

#[tokio::test]
async fn invalid_patch_reports_invalid_input_detail() {
    let policy = ApprovalPolicy::with_rules(Path::new("."), Vec::new());
    let gate = policy.gate(Arc::new(InputBroker::new()), false);
    let result = gate
        .check_with_policy_detail(
            "apply_patch",
            &serde_json::json!({"patch": "not a patch"}),
            None,
            None,
            true,
            false,
        )
        .await;
    match result {
        Err(super::ApprovalFailure::InvalidInput(detail)) => {
            assert!(detail.contains("Begin Patch"), "{detail}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }

    let denied = gate
        .check_with_policy_detail(
            "write",
            &serde_json::json!({"path": "secret.txt", "content": "x"}),
            None,
            None,
            true,
            false,
        )
        .await;
    assert_eq!(
        denied,
        Err(super::ApprovalFailure::Denied("tool requires approval"))
    );
}
