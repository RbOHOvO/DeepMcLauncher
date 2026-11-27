//! 无窗口验证桌面指令、真人审批、事件追赶与本机端点的完整生命周期。

use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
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

use crate::{commands::*, events::forward_events, local_api::LocalApiHandle, DesktopState};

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
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            dropped_pack_paths: Arc::new(Mutex::new(Vec::new())),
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
        let api = LocalApiHandle::publish(
            &self.paths.app_dir,
            self.state().bridge.local_http_dispatcher(),
            12345,
        )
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
    f.state()
        .in_flight
        .lock()
        .unwrap()
        .insert("core_install_demo".into(), tracked.clone());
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

    let shot_dir = tempfile::tempdir().unwrap();
    std::fs::write(shot_dir.path().join("2026-11-26_12.00.00.png"), b"\x89PNG").unwrap();
    std::fs::write(shot_dir.path().join("notes.txt"), b"ignore").unwrap();
    let shots = crate::screenshots::list_screenshots_in_dir(shot_dir.path()).unwrap();
    assert_eq!(shots.len(), 1);
    assert_eq!(shots[0].file_name, "2026-11-26_12.00.00.png");
    let data_url =
        crate::screenshots::read_screenshot_in_dir(shot_dir.path(), "2026-11-26_12.00.00.png")
            .unwrap();
    assert!(data_url.starts_with("data:image/png;base64,"));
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
    let snapshot = dmc_pending_approvals(f.state());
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
        serde_json::to_value(dmc_pending_approvals(f.state())).unwrap(),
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
