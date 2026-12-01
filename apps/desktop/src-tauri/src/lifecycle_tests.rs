//! 验证目录票据、长任务登记、调用方断开与关闭排空。

use super::*;
use crate::file_picker::{dmc_apply_picked_data_root, PickedDirTickets};

#[test]
fn picked_dir_ticket_expiry_capacity_and_single_use() {
    let tmp = tempfile::tempdir().unwrap();
    let store = PickedDirTickets::default();
    let now = Instant::now();
    let issue = || store.issue(tmp.path(), now).unwrap();
    let oldest = issue();
    for _ in 0..31 {
        issue();
    }
    let current = issue();
    let deny = |id: &str, at| {
        assert_eq!(
            store.consume(id, at).unwrap_err().code,
            ErrorCode::SandboxViolation
        )
    };
    deny(&oldest, now);
    deny("forged", now);
    assert_eq!(
        store.consume(&current, now).unwrap().resolved_path,
        tmp.path().canonicalize().unwrap()
    );
    deny(&current, now);
    deny(&issue(), now + Duration::from_secs(300));
    assert!(store.issue(std::path::Path::new("relative"), now).is_err());
    let file = tmp.path().join("file");
    fs::write(&file, b"file").unwrap();
    assert!(store.issue(&file, now).is_err());
}

#[cfg(unix)]
#[test]
fn picked_dir_ticket_refuses_replaced_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("original");
    fs::create_dir(&path).unwrap();
    let store = PickedDirTickets::default();
    let id = store.issue(&path, Instant::now()).unwrap();
    fs::rename(&path, tmp.path().join("moved")).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(
        store.consume(&id, Instant::now()).unwrap_err().code,
        ErrorCode::SandboxViolation
    );
}

#[cfg(unix)]
#[tokio::test]
async fn picked_directory_replaced_during_approval_cannot_commit() {
    let f = Fixture::new();
    let path = f._tmp.path().join("selected");
    fs::create_dir(&path).unwrap();
    let state = f.state();
    let id = state.picked_dirs.issue(&path, Instant::now()).unwrap();
    let core = state.bridge.core();
    let before = core.config_snapshot().await.data_root;
    let mut events = core.events().subscribe();
    let apply = dmc_apply_picked_data_root(f.state(), id);
    let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    fs::rename(&path, f._tmp.path().join("original")).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(dmc_resolve_l3_approval(
        f.state(),
        event.payload["request_id"].as_str().unwrap().into(),
        L3Decision::Approved
    )
    .unwrap());
    assert_eq!(apply.await.error.unwrap().code, ErrorCode::SandboxViolation);
    assert_eq!(core.config_snapshot().await.data_root, before);
}

#[tokio::test]
async fn picked_dir_ticket_applies_only_once_through_desktop() {
    assert_picker_decision(L3Decision::Approved, None).await;
}

#[tokio::test]
async fn picked_dir_denied_or_timed_out_keeps_root_and_consumes_ticket() {
    assert_picker_decision(L3Decision::Denied, Some(ErrorCode::ApprovalDenied)).await;
    assert_picker_decision(L3Decision::Timeout, Some(ErrorCode::ApprovalTimeout)).await;
}

async fn assert_picker_decision(decision: L3Decision, error: Option<ErrorCode>) {
    let f = Fixture::new();
    let state = f.state();
    let path = f._tmp.path().join("chosen");
    fs::create_dir(&path).unwrap();
    let id = state.picked_dirs.issue(&path, Instant::now()).unwrap();
    let core = state.bridge.core();
    let baseline = core.config_snapshot().await.data_root;
    let mut events = core.events().subscribe();
    let apply = dmc_apply_picked_data_root(f.state(), id.clone());
    let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.topic, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED);
    assert_eq!(event.payload["fixed_timeout_secs"], 60);
    assert_eq!(event.payload["command"], "config.update");
    assert_eq!(core.config_snapshot().await.data_root, baseline);
    assert!(dmc_resolve_l3_approval(
        f.state(),
        event.payload["request_id"].as_str().unwrap().into(),
        decision
    )
    .unwrap());
    let response = apply.await;
    let expected = if let Some(code) = error {
        assert_eq!(response.error.unwrap().code, code);
        baseline
    } else {
        assert!(response.ok, "{:?}", response.error);
        Some(path.canonicalize().unwrap())
    };
    assert_eq!(core.config_snapshot().await.data_root, expected);
    assert_eq!(
        dmc_apply_picked_data_root(f.state(), id)
            .await
            .error
            .unwrap()
            .code,
        ErrorCode::SandboxViolation
    );
}

#[tokio::test]
async fn webview_tasks_and_active_work_survive_caller_disconnect_and_drain() {
    let f = Fixture::new();
    let state = f.state();
    let mut releases = Vec::new();
    for label in ["instance.import", "instance.import", "config.get"] {
        let (release, receive) = tokio::sync::oneshot::channel();
        releases.push(release);
        drop(state.run_webview_task(label, async move {
            receive.await.unwrap();
            dmc_core::CallResponse::success(Value::Null)
        }));
    }
    assert_eq!(
        state.active_work_labels(),
        ["instance.import", "instance.import"]
    );
    assert_eq!(state.webview_tasks.len(), 3);
    state.shutdown.cancel();
    state.webview_tasks.close();
    assert!(futures_util::poll!(Box::pin(state.webview_tasks.wait())).is_pending());
    let refused = state
        .run_webview_task("mc.install_instance", async {
            panic!("started after shutdown")
        })
        .await;
    assert_eq!(refused.error.unwrap().code, ErrorCode::Cancelled);
    for release in releases {
        release.send(()).unwrap();
    }
    tokio::time::timeout(Duration::from_secs(2), state.webview_tasks.wait())
        .await
        .unwrap();
    assert!(state.active_work_labels().is_empty());
}

#[test]
fn second_instance_issues_ticket_before_forwarding_relative_pack() {
    use tauri::{Listener, WebviewWindowBuilder};
    let f = Fixture::new();
    let main = WebviewWindowBuilder::new(&f.app, "main", Default::default())
        .build()
        .unwrap();
    let path = f._tmp.path().join("selected.MRPACK");
    fs::write(&path, "archive").unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    main.listen(dmc_core::TAURI_EVENT_NAME, move |event| {
        send.send(serde_json::from_str::<DmcEventEnvelope>(event.payload()).unwrap())
            .unwrap();
    });
    dmc_pending_approvals(f.app.handle().clone(), f.state());
    crate::second_instance(
        f.app.handle(),
        vec![
            "ignore.zip".into(),
            "missing.zip".into(),
            "selected.MRPACK".into(),
        ],
        f._tmp.path().to_str().unwrap().into(),
    );
    let event = recv.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(event.topic, "desktop.open_modpack");
    assert_eq!(event.payload, json!({ "path": path }));
    assert!(f.state().drop_tickets.consume_one(&path).is_ok());
}

#[test]
fn stop_drains_webview_tasks_and_retracts_http_endpoint() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let f = Fixture::new();
    let state = f.state();
    let (api, _) = f.api();
    *state.local_api.lock().unwrap() = Some(api);
    let finished = Arc::new(AtomicBool::new(false));
    let committed = finished.clone();
    let cancel = state.shutdown.child_token();
    drop(state.run_webview_task("instance.import", async move {
        cancel.cancelled().await;
        tokio::task::yield_now().await;
        committed.store(true, Ordering::Release);
        dmc_core::CallResponse::success(Value::Null)
    }));
    state.stop();
    assert!(finished.load(Ordering::Acquire));
    assert!(state.webview_tasks.is_empty());
    assert!(state.active_work_labels().is_empty());
    assert!(read_api_endpoint(&f.paths.app_dir).unwrap().is_none());
    state.stop();
}

#[tokio::test]
async fn crash_export_reads_only_the_current_app_logs_after_approval() {
    use std::io::Read;

    let f = Fixture::new();
    f.instance().await;
    let log = f.paths.app_dir.join("logs/launcher-20261130.log");
    fs::write(
        log,
        "from-this-app Authorization: Bearer private-demo-token\n",
    )
    .unwrap();
    let output = f._tmp.path().join("crash.zip");
    let mut events = f.state().bridge.core().events().subscribe();
    let export = dmc_call(
        f.state(),
        "crash.export_bundle".into(),
        Some(json!({"instance_id":"test", "output_zip_path":output})),
        None,
        None,
    );
    let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.topic, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED);
    assert!(!output.exists());
    assert!(dmc_resolve_l3_approval(
        f.state(),
        event.payload["request_id"].as_str().unwrap().into(),
        L3Decision::Approved
    )
    .unwrap());
    let response = export.await;
    assert!(response.ok, "{:?}", response.error);
    let mut zip = zip::ZipArchive::new(fs::File::open(output).unwrap()).unwrap();
    let mut log = String::new();
    zip.by_name("crash_and_logs/launcher.log")
        .unwrap()
        .read_to_string(&mut log)
        .unwrap();
    assert_eq!(
        log.trim(),
        "from-this-app Authorization: Bearer <REDACTED:token>"
    );
}

#[test]
fn shutdown_releases_idle_stages_but_preserves_active_import_until_last_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let store = DropTicketStore::new(tmp.path());
    let archive = tmp.path().join("a.zip");
    fs::write(&archive, b"archive bytes").unwrap();
    store.record_dropped_paths(std::slice::from_ref(&archive));
    let active = store.stage_for_inspect(&archive).unwrap();
    let staged = active.staged_path.clone();
    store.clear();
    assert_eq!(fs::read(&staged).unwrap(), b"archive bytes");
    drop(active);
    assert!(!staged.exists());
}

#[test]
fn cold_and_forwarded_opens_before_registration_drain_once_after_listener_ready() {
    use crate::modpack_opens::{argv_paths, ModpackOpens};
    use tauri::{Listener, WebviewWindowBuilder};
    let tmp = tempfile::tempdir().unwrap();
    let app = crate::register_commands(mock_builder())
        .build(crate::desktop_context())
        .unwrap();
    let queue = app.state::<ModpackOpens>();
    let cwd = tmp.path();
    for name in ["cold.zip", "warm.mrpack"] {
        fs::write(cwd.join(name), "archive").unwrap();
    }
    queue.enqueue(
        app.handle(),
        argv_paths(["executable.zip", "cold.zip"], cwd),
    );
    crate::second_instance(
        app.handle(),
        vec!["executable".into(), "warm.mrpack".into()],
        cwd.to_string_lossy().into_owned(),
    );
    let paths = FsPaths::from_roots(cwd.join("app"), cwd.join("data"));
    let bridge = DesktopBridge::new(Arc::new(AppCore::open(paths.clone()).unwrap()));
    app.manage(DesktopState {
        bridge,
        picked_dirs: Default::default(),
        webview_tasks: Default::default(),
        active_work: Default::default(),
        allow_close: Default::default(),
        shutdown: CancellationToken::new(),
        local_api: Mutex::new(None),
        in_flight: Default::default(),
        drop_tickets: Arc::new(DropTicketStore::new(&paths.app_dir)),
    });
    let main = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    main.listen(dmc_core::TAURI_EVENT_NAME, move |event| {
        let frame: DmcEventEnvelope = serde_json::from_str(event.payload()).unwrap();
        tx.send(frame.payload["path"].as_str().unwrap().to_owned())
            .unwrap();
    });
    dmc_pending_approvals(app.handle().clone(), app.state());
    dmc_pending_approvals(app.handle().clone(), app.state());
    for name in ["cold.zip", "warm.mrpack"] {
        let path = cwd.join(name);
        assert_eq!(
            PathBuf::from(rx.recv_timeout(Duration::from_secs(1)).unwrap()),
            path
        );
        assert!(app
            .state::<DesktopState>()
            .drop_tickets
            .consume_one(&path)
            .is_ok());
    }
    assert!(rx.try_recv().is_err());
}
