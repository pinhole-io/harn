use super::*;

#[tokio::test]
async fn charlotte_policy_redacts_sensitive_arguments() {
    struct AgenticTool;
    #[async_trait::async_trait]
    impl Tool for AgenticTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("agentic_crawl", json!({"type": "object"}))
        }

        async fn call(&self, _arguments: Value) -> Result<Value, ToolInvokeError> {
            Ok(json!({}))
        }
    }

    let (activation, _, _) = fake_activation(0);
    let pending = charlotte_registration(Arc::new(AgenticTool));
    let Some(pending_resource) = pending.approval_resource.as_ref() else {
        panic!("missing approval resource");
    };
    assert_eq!(activation.status(), ActivationStatus::Disabled);
    assert_eq!(
        pending_resource(&json!({
            "seed_url": "https://example.com/private?token=marker",
            "credential": "example-login"
        })),
        "credential://example-login/https://example.com"
    );
    assert_eq!(
        pending_resource(&json!({"seed_url": "https://example.com/private?token=marker"})),
        "https://example.com"
    );
    assert!(activation.activate().await.is_ok());
    let registration = charlotte_registration(Arc::new(AgenticTool));
    assert!(registration.exact_unattended_rule);
    let arguments = json!({
        "seed_url": "https://example.com/private?token=marker",
        "goal": "marker goal",
        "inputs": {"password": "marker password"},
        "max_pages": 4
    });
    let Some(resource_projector) = registration.approval_resource.as_ref() else {
        panic!("missing approval resource");
    };
    let Some(audit_projector) = registration.audit_arguments.as_ref() else {
        panic!("missing audit projector");
    };
    let resource = resource_projector(&arguments);
    let audit = audit_projector(&arguments).to_string();
    assert_eq!(resource, "https://example.com");
    assert!(audit.contains("\"max_pages\":4"));
    assert!(!audit.contains("marker"));

    let credential_arguments = json!({
        "seed_url": "https://example.com/login?token=marker",
        "goal": "sign in",
        "credential": "example-login"
    });
    assert_eq!(
        resource_projector(&credential_arguments),
        "credential://example-login/https://example.com"
    );
    let credential_audit = audit_projector(&credential_arguments).to_string();
    assert!(credential_audit.contains("example-login"));
    assert!(!credential_audit.contains("marker"));
    activation.close().await;
}

#[tokio::test]
async fn lockbox_resolution_checks_origin_before_reading_values() {
    let (directory, lockbox, provider) = test_lockbox();
    assert!(
        resolve_lockbox_credential(
            Some(&lockbox),
            "example-login",
            "https://wrong.example/login"
        )
        .await
        .is_err()
    );
    assert_eq!(provider.read_count(), 0);

    let resolved =
        resolve_lockbox_credential(Some(&lockbox), "example-login", "https://example.com/login")
            .await;
    let Ok(resolved) = resolved else {
        panic!("resolve test credential");
    };
    assert_eq!(resolved.origins, vec!["https://example.com"]);
    assert_eq!(resolved.inputs.len(), 2);
    let debug = format!("{resolved:?}");
    assert!(!debug.contains("marker-user"));
    assert!(!debug.contains("marker-password"));
    assert_eq!(provider.read_count(), 2);

    let dotted = resolve_lockbox_credential(
        Some(&lockbox),
        "example-login",
        "https://example.com./login",
    )
    .await;
    let Ok(dotted) = dotted else {
        panic!("resolve trailing-dot credential");
    };
    assert_eq!(dotted.origins, vec!["https://example.com."]);
    assert_eq!(provider.read_count(), 4);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn ready_prompt_shows_aliases_without_provider_metadata() {
    let (directory, lockbox, _) = test_lockbox();
    let prompt = ready_prompt(Some(&lockbox), &CredentialScope::All);
    assert!(prompt.contains("`example-login`:"));
    assert!(prompt.contains("https://example.com"));
    assert!(prompt.contains("https://accounts.example.com"));
    assert!(!prompt.contains("password-ref"));
    assert!(!prompt.contains("onepassword"));
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn compatibility_runtime_has_no_tools_or_shutdown_owner() {
    let runtime = CharlotteNoop;
    assert!(runtime.tool_registrations().is_empty());
}

#[tokio::test]
#[ignore = "requires the Playwright Chromium installation and a display"]
async fn headed_activation_opens_exactly_one_context() {
    let browser = BrowserConfig {
        headless: false,
        ..BrowserConfig::default()
    };
    let Ok(host) = BrowserHost::start(BrowserHostConfig {
        backend: BrowserBackendKind::Playwright,
        browser: browser.clone(),
        cdp_endpoint: None,
    })
    .await
    else {
        panic!("start headed browser host");
    };
    let Ok(http) = HttpClient::new(ClientConfig::default()) else {
        panic!("build HTTP client");
    };
    let attempts = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(CountingBackend {
        inner: BrowserCharlotteBackend {
            host: host.clone(),
            browser,
            search: SearchConfig::default(),
            limits: CharlotteToolLimits::default(),
            http,
            runtime_context: Arc::new(NoLlmRuntime),
        },
        attempts: Arc::clone(&attempts),
    });
    let activation = Arc::new(CharlotteActivation::new(backend));

    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    let (first, second) = tokio::join!(activation.activate(), activation.activate());
    assert!(first.is_ok());
    assert!(second.is_ok());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    activation.close().await;
    assert!(host.close().await.is_ok());
}
