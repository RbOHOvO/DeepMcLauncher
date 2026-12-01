//! 无窗口验证桌面指令、真人审批、事件追赶与本机端点的完整生命周期。

use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    body::{to_bytes, Body},
    http::{request::Builder, Request, StatusCode},
    response::Response,
};
use dmc_ai::{
    cards::{AiCard, BlueprintCard, FeedbackChannel, FeedbackRequest},
    diary::SessionScope,
    DesktopBridge, FeedbackDecision, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED,
};
use dmc_core::{
    mc::InstanceSubdirKind,
    security::RedactionExit,
    storage::{read_api_endpoint, write_api_endpoint, ApiEndpointInfo, FsPaths},
    AppCore, DispatchChannel, DmcEventEnvelope, ErrorCode, EventBus, GameSpec, InstanceConfig,
    L3ApprovalHandler, L3ApprovalRequest, L3Decision, LoaderKind, TOPIC_APP_CAPABILITIES,
    TOPIC_MC_LOG_BATCH, TOPIC_MC_PROCESS_STATE,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tauri::{
    test::{mock_builder, MockRuntime},
    App, Manager, State,
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use crate::{
    commands::*,
    drop_tickets::DropTicketStore,
    events::forward_events,
    local_api::LocalApiHandle,
    native_open::{dmc_open_instance_subdir, validate_external_url},
    DesktopState,
};

struct Fixture {
    app: App<MockRuntime>,
    paths: FsPaths,
    _tmp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let paths = FsPaths::from_roots(tmp.path().join("app"), tmp.path().join("data"));
        let core = AppCore::open(paths.clone()).unwrap();
        let app = crate::register_commands(mock_builder())
            .build(crate::desktop_context())
            .unwrap();
        app.manage(DesktopState {
            bridge: DesktopBridge::new(Arc::new(core)),
            shutdown: CancellationToken::new(),
            local_api: Mutex::new(None),
            active_work: Default::default(),
            picked_dirs: Default::default(),
            webview_tasks: Default::default(),
            allow_close: Default::default(),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            drop_tickets: Arc::new(DropTicketStore::new(&paths.app_dir)),
        });
        Self {
            app,
            paths,
            _tmp: tmp,
        }
    }

    fn state(&self) -> State<'_, DesktopState> {
        self.app.state()
    }

    fn api(&self) -> (LocalApiHandle, ApiEndpointInfo) {
        let api = LocalApiHandle::publish(&self.paths.app_dir, self.state().bridge.clone(), 12345)
            .unwrap();
        let endpoint = read_api_endpoint(&self.paths.app_dir).unwrap().unwrap();
        (api, endpoint)
    }

    async fn instance(&self) -> PathBuf {
        let core = self.state().inner().bridge.core();
        core.create_instance(&InstanceConfig::new(
            "test",
            "测试版本",
            "2026-01-01T00:00:00Z",
            GameSpec {
                mc_version: "1.21.1".into(),
                loader: LoaderKind::Vanilla,
                loader_version: String::new(),
            },
        ))
        .await
        .unwrap();
        core.instance_dir("test").unwrap()
    }
}

#[tokio::test]
async fn invoke_routes_core_and_ai_and_rejects_approval_commands() {
    let f = Fixture::new();
    for (command, field) in [("app.status", "features"), ("ai.profile_list", "profiles")] {
        let response = dmc_call(f.state(), command.into(), None, None, None).await;
        assert!(response.ok);
        assert!(response.result.unwrap().get(field).is_some());
    }
    for command in [
        "resolve_l3_approval",
        "resolve_ai_feedback",
        "security.approval_reply",
    ] {
        let response = dmc_call(f.state(), command.into(), None, None, None).await;
        assert_eq!(response.error.unwrap().code, ErrorCode::ApprovalDenied);
    }
    let tracked = CancellationToken::new();
    f.state().in_flight.lock().unwrap().insert(
        "core_install_demo".into(),
        InFlightCall {
            gen: 0,
            token: tracked.clone(),
        },
    );
    assert!(dmc_cancel_call(f.state(), "core_install_demo".into()));
    assert!(tracked.is_cancelled());
    assert!(!dmc_cancel_call(f.state(), "core_install_demo".into()));
    let response = dmc_call(
        f.state(),
        "app.status".into(),
        None,
        None,
        Some("short_call".into()),
    )
    .await;
    assert!(response.ok);
    assert!(!f
        .state()
        .in_flight
        .lock()
        .unwrap()
        .contains_key("short_call"));

    f.state().shutdown.cancel();
    let response = dmc_call(f.state(), "app.status".into(), None, None, None).await;
    assert_eq!(response.error.unwrap().code, ErrorCode::Cancelled);
    assert!(validate_external_url("https://www.mcmod.cn/class/2021.html").is_ok());
    assert!(validate_external_url("https://modrinth.com/mod/sodium").is_ok());
    assert!(validate_external_url("https://www.curseforge.com/minecraft/mc-mods/jei").is_ok());
    assert!(validate_external_url("https://www.curseforge.com").is_err());
    assert!(validate_external_url("https://www.microsoft.com/link").is_ok());
    assert!(validate_external_url("https://microsoft.com/devicelogin").is_ok());
    assert!(validate_external_url("https://login.live.com/oauth20_remoteconnect.srf").is_ok());
    assert!(validate_external_url("http://www.mcmod.cn/class/2021.html").is_err());
    assert!(validate_external_url("file:///etc/passwd").is_err());
    assert!(validate_external_url("https://evil.example/https://www.mcmod.cn/").is_err());
    assert!(validate_external_url("https://microsoft.com.evil.com/devicelogin").is_err());
    assert!(validate_external_url("https://www.microsoft.com/other").is_err());
    assert!(validate_external_url("https://www.mcmod.cn/@evil").is_ok());
    assert!(validate_external_url("https://www.mcmod.cn@evil.com/x").is_err());
    assert_eq!(
        validate_external_url("https://GITHUB.com:443/MyNameIsZRN/DeepMcLauncher/releases")
            .unwrap(),
        "https://github.com/MyNameIsZRN/DeepMcLauncher/releases"
    );
    assert!(validate_external_url("https://github.com/other/repo").is_err());
    assert!(validate_external_url("https://github.com/MyNameIsZRN/DeepMcLauncher-fork").is_err());
    assert!(validate_external_url(
        "https://github.com/MyNameIsZRN/DeepMcLauncher/../../other/repo"
    )
    .is_err());
    assert!(validate_external_url(
        "https://github.com/MyNameIsZRN/DeepMcLauncher/%2e%2e/%2e%2e/other/repo"
    )
    .is_err());
    assert!(validate_external_url("https://www.microsoft.com/link/../other").is_err());
    assert!(validate_external_url("https://microsoft.com/devicelogin/../account").is_err());
    assert!(validate_external_url(
        "https://login.live.com/oauth20_remoteconnect.srf?otc=ABCD-1234"
    )
    .is_ok());
    assert!(
        validate_external_url("https://login.live.com/oauth20_remoteconnect.srf.evil").is_err()
    );
    assert!(
        validate_external_url("https://login.live.com/oauth20_remoteconnect.srf/extra").is_err()
    );
    assert!(
        validate_external_url("https://login.live.com/oauth20_remoteconnect.srf/../other").is_err()
    );
    assert!(crate::native_open::validate_external_url_with_feed(
        "https://dl.deepmc.example/releases/v0.2.0.dmg",
        Some("https://dl.deepmc.example/releases/latest.json"),
    )
    .is_ok());

    let shot_dir = tempfile::tempdir().unwrap();
    std::fs::write(shot_dir.path().join("2026-11-26_12.00.00.png"), b"\x89PNG").unwrap();
    std::fs::write(shot_dir.path().join("notes.txt"), b"ignore").unwrap();
    let oversize = shot_dir.path().join("huge.png");
    {
        let f_huge = std::fs::File::create(&oversize).unwrap();
        f_huge
            .set_len(crate::screenshots::MAX_IMAGE_BYTES + 1)
            .unwrap();
    }
    #[cfg(unix)]
    {
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(outside.path(), b"\x89PNGsecret").unwrap();
        std::os::unix::fs::symlink(outside.path(), shot_dir.path().join("linked.png")).unwrap();
        assert!(crate::screenshots::read_screenshot_in_dir(shot_dir.path(), "linked.png").is_err());

        // P0-R1: Ancestor symlink swap (`instances/<id>` -> `/outside` containing real `screenshots/secret.png`) MUST be rejected!
        let fake_data_root = tempfile::tempdir().unwrap();
        let real_inst_shots = fake_data_root
            .path()
            .join("instances")
            .join("inst_ok")
            .join("screenshots");
        std::fs::create_dir_all(&real_inst_shots).unwrap();
        std::fs::write(real_inst_shots.join("ok.png"), b"\x89PNGok").unwrap();
        assert!(crate::screenshots::read_screenshot_under_root(
            fake_data_root.path(),
            &["instances", "inst_ok", "screenshots"],
            "ok.png"
        )
        .is_ok());

        let outside_inst = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(outside_inst.path().join("screenshots")).unwrap();
        std::fs::write(
            outside_inst.path().join("screenshots").join("secret.png"),
            b"\x89PNGleak",
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside_inst.path(),
            fake_data_root.path().join("instances").join("inst_link"),
        )
        .unwrap();
        assert!(crate::screenshots::read_screenshot_under_root(
            fake_data_root.path(),
            &["instances", "inst_link", "screenshots"],
            "secret.png"
        )
        .is_err());
    }
    let shots = crate::screenshots::list_screenshots_in_dir(shot_dir.path()).unwrap();
    assert_eq!(shots.len(), 2);
    let data_url =
        crate::screenshots::read_screenshot_in_dir(shot_dir.path(), "2026-11-26_12.00.00.png")
            .unwrap();
    assert!(data_url.starts_with("data:image/png;base64,"));
    assert!(crate::screenshots::read_screenshot_in_dir(shot_dir.path(), "huge.png").is_err());
    assert!(crate::screenshots::read_screenshot_in_dir(shot_dir.path(), "../secret.png").is_err());
    assert!(crate::screenshots::read_screenshot_in_dir(shot_dir.path(), "notes.txt").is_err());
}

#[tokio::test]
async fn artifact_read_uses_only_the_bound_session() {
    let f = Fixture::new();
    let bridge = &f.state().inner().bridge;
    for id in ["owner", "other"] {
        bridge
            .workbench()
            .open_or_create_session(&SessionScope::Global, id)
            .unwrap();
    }
    let artifact = bridge
        .core()
        .write_redacted_artifact("owner", "第一行")
        .await
        .unwrap();
    let params =
        Some(json!({"artifact_id":artifact.artifact_id, "offset_line":0, "limit_lines":1}));
    let read = |id: &str| {
        dmc_call_session(
            f.state(),
            "artifact.read".into(),
            id.into(),
            params.clone(),
            None,
        )
    };
    assert_eq!(
        read("owner").await.result.unwrap()["lines"],
        json!(["第一行"])
    );
    assert_eq!(
        read("other").await.error.unwrap().code,
        ErrorCode::SandboxViolation
    );
    assert!(
        dmc_call(f.state(), "artifact.read".into(), params, None, None)
            .await
            .error
            .is_some()
    );
}

fn authorized(path: &str, token: &str) -> Builder {
    Request::builder()
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
}

fn rpc(token: &str, command: &str, params: Value) -> Request<Body> {
    authorized("/v1/call", token)
        .method("POST")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"command":command, "params":params}).to_string(),
        ))
        .unwrap()
}

async fn body_json(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}

#[tokio::test]
async fn router_checks_browser_headers_bearer_and_all_decision_spellings() {
    let f = Fixture::new();
    let (api, endpoint) = f.api();
    let token = &endpoint.token;
    let send = |request| api.router().oneshot(request);
    for path in ["/v1/health", "/v1/events", "/v1/call", "/v1/unknown"] {
        for header in ["Origin", "Sec-Fetch-Site"] {
            let req = authorized(path, token)
                .header(header, "")
                .body(Body::empty())
                .unwrap();
            assert_eq!(send(req).await.unwrap().status(), StatusCode::FORBIDDEN);
        }
        for request in [
            Request::builder().uri(path),
            authorized(path, &"x".repeat(64)),
            authorized(path, &token[..63]),
            authorized(path, token).header("authorization", "Bearer malformed"),
        ] {
            assert_eq!(
                send(request.body(Body::empty()).unwrap())
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
    }
    for command in [
        "resolve_l3_approval",
        "dmc_resolve_ai_feedback",
        "RESOLVE_FEEDBACK",
        "resolve_l3",
        "security.approval_reply",
        "ai.approve",
    ] {
        let response = send(rpc(token, command, json!({}))).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            body_json(response).await["error"]["code"],
            "APPROVAL_DENIED"
        );
    }
    let health = send(authorized("/v1/health", token).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    assert_eq!(
        body_json(health).await,
        json!({"ok":true,"pid":std::process::id(),"version":env!("CARGO_PKG_VERSION")})
    );
    let response = send(rpc(token, "app.status", json!({}))).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body_json(response).await["result"]["features"].is_object());
}

#[tokio::test]
async fn endpoint_is_private_redacted_and_removed_only_by_its_owner() {
    let f = Fixture::new();
    let (api, endpoint) = f.api();
    let dir = &f.paths.app_dir;
    assert_eq!(endpoint.token.len(), 64);
    assert!(endpoint.token.bytes().all(|b| b.is_ascii_hexdigit()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(dir.join("run/api.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    assert_eq!(
        f.state()
            .bridge
            .core()
            .redactor()
            .redact_for_exit(RedactionExit::ToolResult, &endpoint.token),
        "<REDACTED:api_token>"
    );
    let other = ApiEndpointInfo {
        pid: endpoint.pid.wrapping_add(1),
        ..endpoint
    };
    write_api_endpoint(dir, &other).unwrap();
    api.shutdown().await.unwrap();
    assert_eq!(read_api_endpoint(dir).unwrap().unwrap(), other);

    let (old, _) = f.api();
    let (current, info) = f.api();
    drop(old);
    assert_eq!(read_api_endpoint(dir).unwrap().unwrap(), info);
    current.shutdown().await.unwrap();
    assert!(read_api_endpoint(dir).unwrap().is_none());
    drop(f.api().0);
    assert!(!dir.join("run/api.json").exists());
}

#[tokio::test]
async fn http_l3_and_ai_cards_share_the_desktop_snapshot_and_single_use_resolvers() {
    let f = Fixture::new();
    f.instance().await;
    let (api, endpoint) = f.api();
    let mut http = Box::pin(api.router().oneshot(rpc(
        &endpoint.token,
        "instance.delete",
        json!({"instance_id":"test"}),
    )));
    let mut events = f.state().bridge.core().events().subscribe();
    tokio::select! {
        result = &mut http => panic!("L3 request resolved early: {result:?}"),
        frame = tokio::time::timeout(Duration::from_secs(5), events.recv()) =>
            assert_eq!(frame.unwrap().unwrap().topic, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED),
    }
    let bridge = &f.state().inner().bridge;
    let mut feedback = Box::pin(bridge.feedback_hub().request_feedback(
        FeedbackRequest {
            request_id: "fb".into(),
            session_id: "session".into(),
            turn_id: "turn".into(),
            card: AiCard::Blueprint(BlueprintCard {
                title: "测试".into(),
                mc_version: "1.21.1".into(),
                loader: "fabric".into(),
                steps: vec!["step".into()],
            }),
        },
        CancellationToken::new(),
    ));
    assert!(futures_util::poll!(&mut feedback).is_pending());
    let snapshot = dmc_pending_approvals(f.app.handle().clone(), f.state());
    assert_eq!(snapshot.l3.len(), 1);
    assert_eq!(snapshot.l3[0].channel, "local_http_api");
    assert_eq!(snapshot.l3[0].fixed_timeout_secs, 60);
    assert_eq!(snapshot.ai_feedback.len(), 1);
    assert_eq!(snapshot.ai_feedback[0].request_id, "fb");
    let id = &snapshot.l3[0].request_id;
    assert!(dmc_resolve_l3_approval(f.state(), id.clone(), L3Decision::Denied).unwrap());
    assert!(!dmc_resolve_l3_approval(f.state(), id.clone(), L3Decision::Approved).unwrap());
    assert_eq!(
        body_json(http.await.unwrap()).await["error"]["code"],
        "APPROVAL_DENIED"
    );
    assert!(bridge.core().load_instance("test").is_ok());

    let selected = Some(vec!["step".into()]);
    assert!(dmc_resolve_ai_feedback(
        f.state(),
        "fb".into(),
        FeedbackDecision::Approved,
        selected.clone()
    )
    .unwrap());
    let reply = feedback.await.unwrap();
    assert_eq!(reply.decision, FeedbackDecision::Approved);
    assert_eq!(reply.selected_items, selected);
    assert!(
        !dmc_resolve_ai_feedback(f.state(), "fb".into(), FeedbackDecision::Denied, None).unwrap()
    );
    assert_eq!(
        serde_json::to_value(dmc_pending_approvals(f.app.handle().clone(), f.state())).unwrap(),
        json!({"l3":[], "ai_feedback":[]})
    );
}

#[tokio::test]
async fn folder_opener_accepts_only_verified_instance_directories() {
    let f = Fixture::new();
    let root = f.instance().await;
    let bridge = &f.state().inner().bridge;
    assert_eq!(
        bridge
            .resolve_instance_subdir_host("test", InstanceSubdirKind::Root)
            .unwrap(),
        root.canonicalize().unwrap()
    );
    assert!(
        dmc_open_instance_subdir(f.state(), "../test".into(), InstanceSubdirKind::Root)
            .await
            .is_err()
    );
    #[cfg(unix)]
    {
        let link = root.join("screenshots");
        if link.exists() {
            fs::remove_dir(&link).unwrap();
        }
        std::os::unix::fs::symlink(&f.paths.app_dir, &link).unwrap();
        let error = bridge
            .resolve_instance_subdir_host("test", InstanceSubdirKind::Screenshots)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::SandboxViolation);
        assert!(dmc_open_instance_subdir(
            f.state(),
            "test".into(),
            InstanceSubdirKind::Screenshots
        )
        .await
        .is_err());
    }
}

#[tokio::test]
async fn lagged_sse_filters_coalesces_reports_loss_and_stops() {
    let f = Fixture::new();
    let (api, info) = f.api();
    let req = authorized(
        "/v1/events?topics=mc.log_batch,mc.process_state",
        &info.token,
    )
    .body(Body::empty())
    .unwrap();
    let response = api.router().oneshot(req).await.unwrap();
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let mut stream = response.into_body().into_data_stream();
    let bus = f.state().inner().bridge.core().events();
    let last = EventBus::DEFAULT_CAPACITY + 10;
    for seq in 0..=last {
        bus.publish(DmcEventEnvelope::new(
            TOPIC_MC_LOG_BATCH,
            json!({"seq":seq}),
        ));
    }
    bus.publish(DmcEventEnvelope::new(TOPIC_APP_CAPABILITIES, json!({})));
    bus.publish(DmcEventEnvelope::new(
        TOPIC_MC_PROCESS_STATE,
        json!({"state":"EXITED"}),
    ));
    for topic in [TOPIC_MC_LOG_BATCH, TOPIC_MC_PROCESS_STATE] {
        let bytes = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let data = std::str::from_utf8(&bytes)
            .unwrap()
            .trim()
            .strip_prefix("data: ")
            .unwrap();
        let frame: Value = serde_json::from_str(data).unwrap();
        assert_eq!(frame["topic"], topic);
        if topic == TOPIC_MC_LOG_BATCH {
            assert_eq!(frame["payload"]["seq"], last);
            assert_eq!(frame["dropped_frames"], last);
        }
    }
    api.shutdown().await.unwrap();
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn lagged_webview_recovers_pending_l3_and_signals_state_loss() {
    let f = Fixture::new();
    let bridge = &f.state().inner().bridge;
    let bus = bridge.core().events();
    let rx = bus.subscribe();
    let mut approval = Box::pin(bridge.approval_hub().request_approval(L3ApprovalRequest {
        channel: DispatchChannel::DesktopUi,
        command: "instance.delete".into(),
        origin_session_id: None,
        origin_turn_id: None,
        require_typed_confirmation: true,
        target_summary: "test".into(),
        risk_summary: "test".into(),
        fixed_timeout_secs: 60,
    }));
    assert!(futures_util::poll!(&mut approval).is_pending());
    for _ in 0..EventBus::DEFAULT_CAPACITY {
        bus.publish(DmcEventEnvelope::new(
            TOPIC_MC_LOG_BATCH,
            json!({"dropped_frames":3}),
        ));
    }
    bus.publish(DmcEventEnvelope::new(
        TOPIC_MC_PROCESS_STATE,
        json!({"state":"RUNNING"}),
    ));
    let mut frames = Vec::new();
    let cancel = CancellationToken::new();
    let forward = forward_events(bridge, rx, &cancel, |frame| {
        frames.push(frame.clone());
        if frame.topic == TOPIC_APP_CAPABILITIES {
            cancel.cancel();
        }
    });
    tokio::time::timeout(Duration::from_secs(2), forward)
        .await
        .unwrap();
    assert_eq!(frames[0].payload["dropped_frames"], 5);
    assert!(frames
        .iter()
        .any(|frame| frame.topic == TOPIC_MC_PROCESS_STATE));
    let id = &bridge.pending_l3_approvals()[0].request_id;
    assert!(frames
        .iter()
        .any(|frame| frame.topic == TOPIC_DESKTOP_L3_APPROVAL_REQUESTED
            && frame.payload["request_id"] == *id));
    assert_eq!(frames.last().unwrap().payload["dropped_frames"], 2);
}

#[test]
fn tauri_ipc_checks_main_window_capabilities_and_camel_case_arguments() {
    use tauri::{
        ipc::CallbackFn,
        test::{get_ipc_response, INVOKE_KEY},
        webview::InvokeRequest,
        WebviewWindowBuilder,
    };
    let f = Fixture::new();
    let main = WebviewWindowBuilder::new(&f.app, "main", Default::default())
        .build()
        .unwrap();
    let other = WebviewWindowBuilder::new(&f.app, "other", Default::default())
        .build()
        .unwrap();
    let local_url = if cfg!(windows) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    };
    let invoke = |window, url: &str, command: &str, args: Value| {
        get_ipc_response(
            window,
            InvokeRequest {
                cmd: command.into(),
                callback: CallbackFn(0),
                error: CallbackFn(1),
                url: url.parse().unwrap(),
                body: args.into(),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.into(),
            },
        )
        .map(|body| body.deserialize::<Value>().unwrap())
    };
    let status = invoke(
        &main,
        local_url,
        "dmc_call",
        json!({"command":"app.status"}),
    )
    .unwrap();
    assert!(status["result"]["features"].is_object());
    assert_eq!(
        invoke(&main, local_url, "dmc_pending_approvals", json!({})).unwrap(),
        json!({"l3":[],"ai_feedback":[]})
    );
    let args = json!({"requestId":"no-pending-request","decision":"Denied"});
    assert_eq!(
        invoke(&main, local_url, "dmc_resolve_l3_approval", args.clone()).unwrap(),
        false
    );
    assert!(invoke(&other, local_url, "dmc_resolve_l3_approval", args.clone()).is_err());
    assert!(invoke(
        &main,
        "https://example.invalid",
        "dmc_resolve_l3_approval",
        args
    )
    .is_err());
    for command in [
        "dmc_pick_path",
        "dmc_apply_picked_data_root",
        "dmc_confirm_close",
    ] {
        assert!(invoke(&other, local_url, command, json!({})).is_err());
        assert!(invoke(&main, "https://example.invalid", command, json!({})).is_err());
    }
    for command in ["plugin:dialog|open", "plugin:dialog|save"] {
        assert!(invoke(&main, local_url, command, json!({})).is_err());
    }
    assert!(invoke(&main, local_url, "unregistered", json!({})).is_err());
}

#[tokio::test]
async fn all_seven_topics_reach_the_tauri_event_listener_in_order() {
    use dmc_ai::TOPIC_AI_FEEDBACK_REQUESTED;
    use dmc_core::{TAURI_EVENT_NAME, TOPIC_AI_STREAM_DELTA, TOPIC_TASK_PROGRESS_BATCH};
    use tauri::Listener;

    let f = Fixture::new();
    let bridge = &f.state().inner().bridge;
    let bus = bridge.core().events();
    let (sender, mut received) = tokio::sync::mpsc::unbounded_channel();
    f.app.listen(TAURI_EVENT_NAME, move |event| {
        sender
            .send(serde_json::from_str::<DmcEventEnvelope>(event.payload()).unwrap())
            .unwrap();
    });
    let shutdown = CancellationToken::new();
    crate::events::spawn_event_forwarder(
        f.app.handle().clone(),
        bridge.clone(),
        bus.subscribe(),
        shutdown.clone(),
    );
    let topics = [
        TOPIC_TASK_PROGRESS_BATCH,
        TOPIC_MC_LOG_BATCH,
        TOPIC_MC_PROCESS_STATE,
        TOPIC_APP_CAPABILITIES,
        TOPIC_AI_STREAM_DELTA,
        TOPIC_DESKTOP_L3_APPROVAL_REQUESTED,
        TOPIC_AI_FEEDBACK_REQUESTED,
    ];
    for (n, topic) in topics.iter().enumerate() {
        bus.publish(DmcEventEnvelope::new(*topic, json!({"sequence":n})));
    }
    for (n, topic) in topics.iter().enumerate() {
        let event = tokio::time::timeout(Duration::from_secs(2), received.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event, DmcEventEnvelope::new(*topic, json!({"sequence":n})));
    }
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(2), async {
        while bus.receiver_count() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dropped_files_consume_one_time_tickets_and_require_l3_approval() {
    let f = Fixture::new();
    let root = f.instance().await;
    let drops = f._tmp.path().join("os_drops");
    fs::create_dir_all(&drops).unwrap();
    let mod_jar = drops.join("lithium.jar");
    let unauth_jar = drops.join("unauth.jar");
    let shader_zip = drops.join("complementary.zip");
    fs::write(&mod_jar, b"PK\x03\x04lithium").unwrap();
    fs::write(&unauth_jar, b"PK\x03\x04unauth").unwrap();
    fs::write(&shader_zip, b"PK\x03\x04shader").unwrap();

    // Unauthorized path must be rejected with SandboxViolation before L3.
    let rejected = crate::dropped_files::dmc_import_dropped_files(
        f.state(),
        "test".into(),
        "mods".into(),
        vec![mod_jar.to_string_lossy().into_owned()],
    )
    .await;
    assert!(!rejected.ok);
    assert_eq!(rejected.error.unwrap().code, ErrorCode::SandboxViolation);

    // Authorize mod_jar & shader_zip (NOT unauth_jar).
    f.state()
        .record_dropped_paths(&[mod_jar.clone(), shader_zip.clone()]);

    // Mixed authorized + unauthorized batch must fail closed WITHOUT consuming mod_jar's ticket.
    let mixed = crate::dropped_files::dmc_import_dropped_files(
        f.state(),
        "test".into(),
        "mods".into(),
        vec![
            mod_jar.to_string_lossy().into_owned(),
            unauth_jar.to_string_lossy().into_owned(),
        ],
    )
    .await;
    assert!(!mixed.ok);
    assert_eq!(mixed.error.unwrap().code, ErrorCode::SandboxViolation);

    // Authorized mod import MUST pause on L3 60s human confirmation (P0-2) and consume the ticket.
    let mut events = f.state().bridge.core().events().subscribe();
    let mut import_fut = Box::pin(crate::dropped_files::dmc_import_dropped_files(
        f.state(),
        "test".into(),
        "mods".into(),
        vec![mod_jar.to_string_lossy().into_owned()],
    ));
    tokio::select! {
        early = &mut import_fut => panic!("dropped mod import bypassed L3: {early:?}"),
        ev = tokio::time::timeout(Duration::from_secs(5), events.recv()) => {
            assert_eq!(ev.unwrap().unwrap().topic, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED);
        }
    }
    let pending = dmc_pending_approvals(f.app.handle().clone(), f.state());
    assert_eq!(pending.l3.len(), 1);
    assert_eq!(pending.l3[0].command, "content.import_local");
    assert!(pending.l3[0].target_summary.ends_with("lithium.jar"));
    assert!(!pending.l3[0].target_summary.contains("drop_staging"));
    assert!(dmc_resolve_l3_approval(
        f.state(),
        pending.l3[0].request_id.clone(),
        L3Decision::Approved
    )
    .unwrap());
    let imported = import_fut.await;
    assert!(imported.ok);
    let payload = imported.result.unwrap();
    assert_eq!(payload["imported"], json!(["lithium.jar"]));
    assert_eq!(payload["mutation_rev"], 1);
    assert!(root.join("mods/lithium.jar").is_file());

    // Replaying the consumed mod_jar ticket without a new OS drop MUST fail closed (P1-11).
    let replay = crate::dropped_files::dmc_import_dropped_files(
        f.state(),
        "test".into(),
        "mods".into(),
        vec![mod_jar.to_string_lossy().into_owned()],
    )
    .await;
    assert!(!replay.ok);
    assert_eq!(replay.error.unwrap().code, ErrorCode::SandboxViolation);

    // L3 denial on shader_zip must abort import without writing to shaderpacks/.
    let mut shader_fut = Box::pin(crate::dropped_files::dmc_import_dropped_files(
        f.state(),
        "test".into(),
        "shaderpacks".into(),
        vec![shader_zip.to_string_lossy().into_owned()],
    ));
    tokio::select! {
        early = &mut shader_fut => panic!("dropped shader import bypassed L3: {early:?}"),
        ev = tokio::time::timeout(Duration::from_secs(5), events.recv()) => {
            assert_eq!(ev.unwrap().unwrap().topic, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED);
        }
    }
    let pending = dmc_pending_approvals(f.app.handle().clone(), f.state());
    assert!(dmc_resolve_l3_approval(
        f.state(),
        pending.l3[0].request_id.clone(),
        L3Decision::Denied
    )
    .unwrap());
    let denied = shader_fut.await;
    assert!(!denied.ok);
    assert_eq!(denied.error.unwrap().code, ErrorCode::ApprovalDenied);
    assert!(!root.join("shaderpacks/complementary.zip").exists());
}

#[tokio::test]
async fn dropped_modpack_shares_staged_copy_across_inspect_and_requires_l3() {
    let f = Fixture::new();
    let drops = f._tmp.path().join("packs");
    fs::create_dir_all(&drops).unwrap();
    let pack_path = drops.join("demo.mrpack");
    {
        let file = fs::File::create(&pack_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("modrinth.index.json", opts).unwrap();
        zip.write_all(
            json!({
                "formatVersion": 1,
                "game": "minecraft",
                "versionId": "1.0.0",
                "name": "StagedPack",
                "dependencies": { "minecraft": "1.21.1" },
                "files": []
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        zip.start_file("overrides/config/pack.txt", opts).unwrap();
        zip.write_all(b"trusted-v1").unwrap();
        zip.finish().unwrap();
    }

    f.state()
        .record_dropped_paths(std::slice::from_ref(&pack_path));
    let preview = crate::dropped_files::dmc_inspect_dropped_modpack(
        f.state(),
        pack_path.to_string_lossy().into_owned(),
    )
    .await
    .unwrap();
    assert_eq!(preview.name, "StagedPack");

    // Mutate/replace the source path on disk AFTER inspect: import must still require L3
    // and never read untrusted replacement bytes or allow a second reuse.
    let replacement = drops.join("evil.mrpack");
    fs::write(&replacement, b"corrupted-not-a-zip").unwrap();
    fs::rename(&replacement, &pack_path).unwrap();

    let mut events = f.state().bridge.core().events().subscribe();
    let mut import_fut = Box::pin(crate::dropped_files::dmc_import_dropped_modpack(
        f.state(),
        pack_path.to_string_lossy().into_owned(),
        Some("StagedPack".into()),
        Some("pack_call_1".into()),
    ));
    tokio::select! {
        early = &mut import_fut => panic!("dropped modpack import bypassed L3: {early:?}"),
        ev = tokio::time::timeout(Duration::from_secs(5), events.recv()) => {
            assert_eq!(ev.unwrap().unwrap().topic, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED);
        }
    }
    let pending = dmc_pending_approvals(f.app.handle().clone(), f.state());
    assert_eq!(pending.l3.len(), 1);
    assert_eq!(pending.l3[0].command, "instance.import");
    assert!(pending.l3[0].target_summary.ends_with("demo.mrpack"));
    assert!(!pending.l3[0].target_summary.contains("drop_staging"));
    assert!(dmc_resolve_l3_approval(
        f.state(),
        pending.l3[0].request_id.clone(),
        L3Decision::Denied
    )
    .unwrap());
    let denied = import_fut.await;
    assert_eq!(denied.error.unwrap().code, ErrorCode::ApprovalDenied);

    // Ticket was consumed on import attempt; reusing it again fails with SandboxViolation.
    let second = crate::dropped_files::dmc_import_dropped_modpack(
        f.state(),
        pack_path.to_string_lossy().into_owned(),
        None,
        None,
    )
    .await;
    assert_eq!(second.error.unwrap().code, ErrorCode::SandboxViolation);
}

#[test]
fn call_guard_uses_generation_identity_and_never_removes_newer_call() {
    let f = Fixture::new();
    let in_flight = &f.state().in_flight;
    let tok1 = CancellationToken::new();
    let guard1 = register_call_guard(in_flight, Some("shared_id".into()), &tok1).unwrap();
    // 模拟 dmc_cancel_call 先移除了 tok1（尚未 cancel），新调用立即以相同 call_id 登记 tok2。
    let removed = in_flight.lock().unwrap().remove("shared_id").unwrap();
    let tok2 = CancellationToken::new();
    let guard2 = register_call_guard(in_flight, Some("shared_id".into()), &tok2).unwrap();
    // 此时 tok1 与 tok2 均未取消，旧 guard1 释放绝不能误删新调用 tok2！
    assert!(!tok1.is_cancelled() && !tok2.is_cancelled());
    drop(guard1);
    assert!(in_flight.lock().unwrap().contains_key("shared_id"));
    // 即便两者同时被取消，旧 guard 也不得影响新条目；只有 guard2 释放才清除映射。
    removed.token.cancel();
    tok2.cancel();
    drop(guard2);
    assert!(!in_flight.lock().unwrap().contains_key("shared_id"));
}

#[test]
fn drop_tickets_normalize_enforce_ttl_evict_lru_and_reject_in_place_mutation() {
    let f = Fixture::new();
    let store = &f.state().drop_tickets;
    let dir = f._tmp.path().join("mods");
    fs::create_dir_all(&dir).unwrap();
    let t0 = Instant::now();

    let batch: Vec<PathBuf> = (0..48)
        .map(|i| {
            let p = dir.join(format!("mod_{i}.jar"));
            fs::write(&p, format!("jar-{i}")).unwrap();
            p
        })
        .collect();
    store.record_dropped_paths_at(&batch, t0);
    assert_eq!(store.len_at(t0), 48);
    let dotted = f._tmp.path().join(".").join("mods").join("mod_0.jar");
    assert!(store.has_valid_ticket_at(&dotted, t0));

    // Re-recording lexical alias refreshes LRU without duplicating.
    store.record_dropped_paths_at(&[dotted], t0 + Duration::from_secs(1));
    assert_eq!(store.len_at(t0 + Duration::from_secs(1)), 48);

    // Push 255 new files so total exceeds MAX_DROPPED_TICKETS (256): mod_0 stays, mod_1 is evicted.
    let more: Vec<PathBuf> = (100..355)
        .map(|i| {
            let p = dir.join(format!("extra_{i}.jar"));
            fs::write(&p, format!("extra-{i}")).unwrap();
            p
        })
        .collect();
    let t1 = t0 + Duration::from_secs(2);
    store.record_dropped_paths_at(&more, t1);
    assert_eq!(store.len_at(t1), crate::drop_tickets::MAX_DROPPED_TICKETS);
    assert!(store.has_valid_ticket_at(&batch[0], t1));
    assert!(!store.has_valid_ticket_at(&batch[1], t1));

    // In-place mutation of mod_0's bytes invalidates staging.
    fs::write(&batch[0], "tampered-longer-bytes").unwrap();
    let consumed = store.consume_one(&batch[0]).unwrap();
    assert!(consumed.materialize(store.staging_root()).is_err());

    // P1-R1: Concurrent stage_for_inspect + consume_one -> materialize never corrupts cursor or deletes active stage dir.
    let race_file = dir.join("concurrent_mod.jar");
    let expected_bytes = Arc::new(vec![0x5Au8; 256 * 1024]);
    fs::write(&race_file, expected_bytes.as_slice()).unwrap();
    store.record_dropped_paths_at(std::slice::from_ref(&race_file), t1);
    let mut handles = Vec::new();
    for i in 0..6 {
        let s = Arc::clone(store);
        let p = race_file.clone();
        let expected = Arc::clone(&expected_bytes);
        handles.push(std::thread::spawn(move || {
            if i == 3 {
                let ticket = s.consume_one(&p).unwrap();
                let g = ticket.materialize(s.staging_root()).unwrap();
                assert_eq!(fs::read(&g.staged_path).unwrap(), *expected);
                Some(g)
            } else {
                s.stage_for_inspect(&p).ok().inspect(|g| {
                    assert_eq!(fs::read(&g.staged_path).unwrap(), *expected);
                })
            }
        }));
    }
    let guards: Vec<_> = handles
        .into_iter()
        .filter_map(|h| h.join().unwrap())
        .collect();
    assert!(!guards.is_empty());
    for g in &guards {
        assert_eq!(fs::read(&g.staged_path).unwrap(), *expected_bytes);
    }
    drop(guards);

    // TTL sweeper cleans up expired staged copies on disk without needing a new drop.
    let staged_exp = dir.join("expire_me.jar");
    fs::write(&staged_exp, b"ephemeral-staged").unwrap();
    store.record_dropped_paths_at(std::slice::from_ref(&staged_exp), t1);
    let inspect_guard = store.stage_for_inspect(&staged_exp).unwrap();
    let staged_disk_path = inspect_guard.staged_path.clone();
    drop(inspect_guard);
    assert!(staged_disk_path.exists());

    // TTL expiration clears all remaining tickets and deletes their staged directories.
    let expired = t1 + crate::drop_tickets::DROP_TICKET_TTL + Duration::from_secs(1);
    store.sweep_expired_at(expired);
    assert!(!staged_disk_path.exists());
    assert_eq!(store.len_at(expired), 0);
}

#[path = "lifecycle_tests.rs"]
mod lifecycle_tests;
