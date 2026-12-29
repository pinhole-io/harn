use super::*;

#[tokio::test]
async fn pause_resume_and_cancel_are_durable_operations() {
    let root = temp_root("lifecycle");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let state = match crate::server::state::boot_with(
        Arc::new(Reply {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }

    let mut future = request("lifecycle");
    future.wake_at_ms = Some(super::super::job::now_ms() + 60_000);
    if let Err(error) = coordinator.dispatch(future.clone()).await {
        panic!("dispatch: {}", error.message());
    }
    assert!(coordinator.dispatch(future).await.is_ok());
    let mut conflict = request("lifecycle");
    conflict.prompt = "Different work.".to_string();
    assert!(matches!(
        coordinator.dispatch(conflict).await,
        Err(DispatchError::Conflict)
    ));
    let paused = match coordinator.pause("lifecycle").await {
        Ok(view) => view,
        Err(error) => panic!("pause: {}", error.message()),
    };
    assert_eq!(paused.status, JobStatus::Paused);
    let resumed = match coordinator.resume("lifecycle").await {
        Ok(view) => view,
        Err(error) => panic!("resume: {}", error.message()),
    };
    assert_eq!(resumed.status, JobStatus::Scheduled);
    let cancelled = match coordinator.cancel("lifecycle").await {
        Ok(view) => view,
        Err(error) => panic!("cancel: {}", error.message()),
    };
    assert_eq!(cancelled.id, "lifecycle");
    assert!(coordinator.list().await.is_ok_and(|jobs| jobs.is_empty()));

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}
