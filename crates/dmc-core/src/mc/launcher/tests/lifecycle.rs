//! Subprocess transitions, graceful termination and pre-spawn cancellation.

use super::*;

#[tokio::test]
async fn spawns_process_orders_starting_running_exited_and_redacts_logs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let launcher = ProcessLauncher::new(bus);
    let hook = Arc::new(RecordingHook::new());

    let secret = "tok_live_top_secret_42";
    #[cfg(unix)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".to_string(),
            format!("echo 'booting --accessToken {secret}'; sleep 0.08; echo 'ready'"),
        ],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };
    #[cfg(windows)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("cmd"),
        args: vec![
            "/C".to_string(),
            format!("echo booting --accessToken {secret} & echo ready"),
        ],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };

    let redactor: LogRedactorFn = Arc::new(|line: &str| line.to_string());
    let handle = launcher
        .spawn_process(
            "inst_smoke",
            Some("clone_test"),
            &spec,
            vec![secret.to_string()],
            redactor,
            hook.clone(),
        )
        .await
        .expect("spawn test process");

    assert!(handle.pid > 0);

    // Wait until process exits and observe log batch + process state events.
    let mut saw_log_batch = false;
    let mut saw_exited = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && (!saw_log_batch || !saw_exited) {
        if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            if env.topic == TOPIC_MC_LOG_BATCH {
                let batch: McLogBatch =
                    serde_json::from_value(env.payload.clone()).expect("parse McLogBatch");
                assert_eq!(batch.clone_id.as_deref(), Some("clone_test"));
                for line in &batch.lines {
                    assert!(
                        !line.contains(secret),
                        "secret leaked into EventBus log batch"
                    );
                }
                saw_log_batch = true;
            } else if env.topic == TOPIC_MC_PROCESS_STATE {
                let st: McProcessStateEvent =
                    serde_json::from_value(env.payload.clone()).expect("parse McProcessStateEvent");
                assert_eq!(st.clone_id.as_deref(), Some("clone_test"));
                if st.state == RunState::Exited {
                    assert_eq!(st.stop_reason.as_deref(), Some("normal_exit"));
                    saw_exited = true;
                }
            }
        }
    }

    assert!(saw_log_batch, "expected at least one 50ms McLogBatch event");
    assert!(saw_exited, "expected EXITED McProcessStateEvent");

    let recorded = hook.events.lock().await.clone();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0], "STARTING");
    assert!(recorded[1].starts_with("RUNNING:"));
    assert_eq!(recorded[2], "EXITED:Some(0)");

    let log_contents = std::fs::read_to_string(&handle.log_file).expect("read persisted log");
    assert!(
        !log_contents.contains(secret),
        "secret leaked into log file"
    );
    assert!(log_contents.contains("<REDACTED:mc_token>"));
    assert!(log_contents.contains("ready"));
}

#[tokio::test]
async fn stop_run_terminates_sleeping_process_gracefully() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let launcher = ProcessLauncher::new(bus);
    let hook = Arc::new(RecordingHook::new());

    #[cfg(unix)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sleep"),
        args: vec!["15".to_string()],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };
    #[cfg(windows)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("ping"),
        args: vec!["-n".to_string(), "15".to_string(), "127.0.0.1".to_string()],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };

    let redactor: LogRedactorFn = Arc::new(|line: &str| line.to_string());
    let handle = launcher
        .spawn_process("inst_stop", None, &spec, vec![], redactor, hook.clone())
        .await
        .expect("spawn sleeping process");

    assert!(launcher.active_run_ids().await.contains(&handle.run_id));

    launcher
        .stop_run(&handle.run_id, Duration::from_millis(300))
        .await
        .expect("send graceful stop");

    let mut saw_exited = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !saw_exited {
        if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            if env.topic == TOPIC_MC_PROCESS_STATE {
                let st: McProcessStateEvent =
                    serde_json::from_value(env.payload.clone()).expect("parse McProcessStateEvent");
                if st.run_id == handle.run_id && st.state == RunState::Exited {
                    assert_eq!(st.stop_reason.as_deref(), Some("user_stop"));
                    saw_exited = true;
                }
            }
        }
    }

    assert!(saw_exited, "expected EXITED state after stop_run");
    assert!(launcher.active_run_ids().await.is_empty());

    let recorded = hook.events.lock().await.clone();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0], "STARTING");
    assert!(recorded[1].starts_with("RUNNING:"));
    assert!(recorded[2].starts_with("EXITED:"));
}

#[cfg(unix)]
struct StopOutcomeHook {
    outcome: Mutex<Option<(Option<i32>, bool)>>,
}

#[cfg(unix)]
#[async_trait]
impl RunLifecycleHook for StopOutcomeHook {
    async fn on_starting(&self, _record: &ActiveRunRecord) -> DmcResult<()> {
        Ok(())
    }
    async fn on_running(&self, _run_id: &str, _pid: u32, _ns: Option<i64>) -> DmcResult<()> {
        Ok(())
    }
    async fn on_exited(&self, _run_id: &str, exit_code: Option<i32>) -> DmcResult<()> {
        *self.outcome.lock().await = Some((exit_code, false));
        Ok(())
    }
    async fn on_exited_with_stop(
        &self,
        _run_id: &str,
        exit_code: Option<i32>,
        stopped_by_user: bool,
    ) -> DmcResult<()> {
        *self.outcome.lock().await = Some((exit_code, stopped_by_user));
        Ok(())
    }
}

#[cfg(unix)]
#[tokio::test]
async fn exit_hook_distinguishes_natural_crash_from_user_stop() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bus = EventBus::default();
    let launcher = ProcessLauncher::new(bus);
    let redactor: LogRedactorFn = Arc::new(|line: &str| line.to_string());

    let crash_hook = Arc::new(StopOutcomeHook {
        outcome: Mutex::new(None),
    });
    let crash_spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), "exit 7".into()],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };
    launcher
        .spawn_process(
            "inst_crash",
            None,
            &crash_spec,
            vec![],
            redactor.clone(),
            crash_hook.clone(),
        )
        .await
        .expect("spawn crash");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && crash_hook.outcome.lock().await.is_none() {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(*crash_hook.outcome.lock().await, Some((Some(7), false)));

    let stop_hook = Arc::new(StopOutcomeHook {
        outcome: Mutex::new(None),
    });
    let sleep_spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sleep"),
        args: vec!["15".into()],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };
    let handle = launcher
        .spawn_process(
            "inst_stop_flag",
            None,
            &sleep_spec,
            vec![],
            redactor,
            stop_hook.clone(),
        )
        .await
        .expect("spawn sleep");
    launcher
        .stop_run(&handle.run_id, Duration::from_millis(300))
        .await
        .expect("stop sleep");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && stop_hook.outcome.lock().await.is_none() {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let (_, stopped) = stop_hook
        .outcome
        .lock()
        .await
        .expect("stop outcome recorded");
    assert!(stopped, "stop_run must pass stopped_by_user = true");
}

#[cfg(unix)]
#[tokio::test]
async fn fresh_app_only_stops_registered_child_with_bound_signal_handle() {
    let (_temp, core, mut child) = detached_fixture(false).await;
    let result = core.stop_run("detached").await;
    #[cfg(not(target_os = "linux"))]
    assert!(result.is_err());
    if let Err(error) = result {
        assert_eq!(error.code, crate::ErrorCode::Conflict);
        assert!(child.try_wait().unwrap().is_none());
        child.kill().await.unwrap();
        return;
    }
    let exit = child.wait().await.unwrap();
    assert!(!exit.success());
    let row = core.db().unwrap().get_run("detached").unwrap().unwrap();
    assert_eq!(row.state, RunState::Exited);
    assert!(row.stopped_by_user);
}

#[cfg(unix)]
#[tokio::test]
async fn fresh_app_never_signals_live_pid_with_mismatched_start_time() {
    let (_temp, core, mut child) = detached_fixture(true).await;
    assert_eq!(
        core.stop_run("detached").await.unwrap_err().code,
        crate::ErrorCode::ProcessNotFound
    );
    assert!(child.try_wait().unwrap().is_none());
    let row = core.db().unwrap().get_run("detached").unwrap().unwrap();
    assert_eq!(row.state, RunState::Exited);
    assert!(!row.stopped_by_user);
    child.kill().await.unwrap();
}

#[cfg(unix)]
async fn detached_fixture(
    mismatched: bool,
) -> (tempfile::TempDir, crate::AppCore, tokio::process::Child) {
    let temp = tempfile::tempdir().unwrap();
    let paths =
        crate::storage::FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    let core = crate::AppCore::open(paths).unwrap();
    let child = Command::new("sleep")
        .arg("30")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    let start = query_proc_start_time_ns(pid).unwrap();
    let db = core.db().unwrap();
    db.insert_run_starting("detached", "mc", None).unwrap();
    let recorded = if mismatched {
        start - 5_000_000_000
    } else {
        start
    };
    db.mark_run_running("detached", pid, recorded).unwrap();
    (temp, core, child)
}

#[tokio::test]
async fn cancellation_after_starting_record_prevents_process_spawn() {
    let temp = tempfile::tempdir().unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let hook = Arc::new(RecordingHook {
        cancel_on_starting: Some(cancel.clone()),
        ..RecordingHook::new()
    });
    let bus = EventBus::default();
    let mut events = bus.subscribe();
    let manager = ProcessLauncher::new(bus);
    let spec = LaunchCommandSpec {
        program: temp.path().join("must-not-spawn"),
        working_dir: temp.path().to_owned(),
        args: Vec::new(),
        env: BTreeMap::new(),
    };
    let error = manager
        .launch_with_run_id(
            new_run_id(),
            "cancelled",
            None,
            &spec,
            Vec::new(),
            GameLogRedactor::Callback(Arc::new(str::to_owned)),
            hook.clone(),
            &cancel,
            || panic!("cancelled launch spawned a process"),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::Cancelled);
    assert_eq!(*hook.events.lock().await, ["STARTING", "EXITED:None"]);
    let starting = events.try_recv().unwrap();
    let exited = events.try_recv().unwrap();
    assert_eq!(starting.payload["state"], "STARTING");
    assert_eq!(exited.payload["state"], "EXITED");
    assert_eq!(exited.payload["stop_reason"], "cancelled_before_spawn");
}
