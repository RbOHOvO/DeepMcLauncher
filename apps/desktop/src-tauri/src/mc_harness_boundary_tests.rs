//! Exercise the native /v1/call middleware and desktop command registry without binding a socket.

use std::sync::Arc;

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use dmc_ai::{export_desktop_command_schemas, DesktopBridge};
use dmc_core::{
    storage::{read_api_endpoint, FsPaths},
    AppCore, CallRequest, CallResponse, ErrorCode, GameSpec, InstanceConfig, LoaderKind,
};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use crate::local_api::LocalApiHandle;

struct Native {
    api: LocalApiHandle,
    bridge: DesktopBridge,
    token: String,
    _dir: tempfile::TempDir,
}

impl Native {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
        let bridge = DesktopBridge::new(Arc::new(AppCore::open(paths.clone()).unwrap()));
        let api = LocalApiHandle::publish(&paths.app_dir, bridge.clone(), 12345).unwrap();
        let token = read_api_endpoint(&paths.app_dir).unwrap().unwrap().token;
        Self {
            api,
            token,
            bridge,
            _dir: dir,
        }
    }

    async fn http(
        &self,
        cmd: &str,
        params: Value,
        header: Option<(&str, &str)>,
    ) -> (StatusCode, CallResponse) {
        let mut req = Request::post("/v1/call")
            .header("authorization", format!("Bearer {}", self.token))
            .header("content-type", "application/json");
        if let Some((key, value)) = header {
            req = req.header(key, value);
        }
        let body = json!({"command":cmd,"params":params});
        let response = self
            .api
            .router()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
}

#[tokio::test]
async fn valid_bearer_still_rejects_each_browser_header() {
    let native = Native::new();
    let (status, reply) = native.http("app.status", json!({}), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(reply.ok);
    for header in [("origin", "null"), ("sec-fetch-site", "same-origin")] {
        let (status, reply) = native.http("app.status", json!({}), Some(header)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(reply.error.unwrap().code, ErrorCode::ApprovalDenied);
    }
}

#[tokio::test]
async fn approval_and_feedback_decisions_are_native_only() {
    let native = Native::new();
    for command in [
        "dmc_resolve_l3_approval",
        "dmc_resolve_ai_feedback",
        "resolve_l3_approval",
        "resolve_ai_feedback",
        "ai.resolve_feedback",
        "security.approval_reply",
    ] {
        assert!(export_desktop_command_schemas(Some(command)).is_err());
        let (status, reply) = native.http(command, json!({}), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(reply.error.unwrap().code, ErrorCode::ApprovalDenied);
    }
}

#[tokio::test]
async fn offline_preflight_and_presets_dispatch_without_model_credentials() {
    let native = Native::new();
    let instance = "test-pack";
    native
        .bridge
        .core()
        .create_instance(&InstanceConfig::new(
            instance,
            "Test",
            "2026-01-01T00:00:00Z",
            GameSpec {
                mc_version: "1.21.1".into(),
                loader: LoaderKind::Vanilla,
                loader_version: String::new(),
            },
        ))
        .await
        .unwrap();

    let params = json!({"instance_id":instance});
    let (status, reply) = native.http("mc.preflight", params.clone(), None).await;
    assert_eq!(status, StatusCode::OK);
    let report = reply.result.unwrap();
    assert_eq!(report["target"]["instance_id"], instance);
    for (cmd, input) in [("mc.preflight", params), ("ai.presets_list", json!({}))] {
        let schema = &export_desktop_command_schemas(Some(cmd)).unwrap()[cmd];
        assert_eq!(schema["risk_policy"], "safe");
        let out = native
            .bridge
            .invoke_desktop(
                CallRequest {
                    command: cmd.into(),
                    params: input,
                    confirm_token: None,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        if cmd == "mc.preflight" {
            assert_eq!(schema["offline_supported"], true);
            assert_eq!(out["findings"], report["findings"]);
        } else {
            assert!(out["presets"]
                .as_array()
                .is_some_and(|list| list.len() >= 6));
        }
    }
}

#[tokio::test]
async fn authenticated_session_list_uses_shared_bridge_and_normalized_decisions_are_forbidden() {
    let n = Native::new();
    let params = json!({"scope":{"kind":"global"}});
    let (status, reply) = n.http("ai.session_list", params.clone(), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply.result.unwrap()["sessions"], json!([]));
    let (_, opened) = n
        .http(
            "ai.session_open",
            json!({"scope":{"kind":"global"},"session_id":"online"}),
            None,
        )
        .await;
    assert!(opened.ok);
    let (_, list) = n.http("ai.session_list", params, None).await;
    assert_eq!(list.result.unwrap()["sessions"][0]["session_id"], "online");
    for decision in [
        "l3.deny",
        "deny L3",
        " AI.ReSolVe-FeedBack ",
        "DMC.Resolve.AI_Feedback",
        "l3. confirm",
        " security . APProval_reply ",
        " ai . feedBack . decide ",
    ] {
        let (status, reply) = n.http(decision, json!({}), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(reply.error.unwrap().code, ErrorCode::ApprovalDenied);
    }
}

#[tokio::test]
async fn anonymous_health_challenge_precedes_authenticated_pid_and_root_proof() {
    use dmc_core::storage::{data_root_identity, read_api_endpoint_record};
    let n = Native::new();
    let paths = n.bridge.core().paths().unwrap();
    let record = read_api_endpoint_record(&paths.app_dir).unwrap().unwrap();
    let observed = dmc_core::mc::query_proc_start_time_ns(std::process::id())
        .and_then(|ns| u64::try_from(ns).ok())
        .unwrap();
    assert_eq!(record.process_birth_ns, Some(observed));
    assert!(record.owner_is_live().unwrap());
    let get = |bearer: bool| {
        let mut req = Request::get("/v1/health");
        if bearer {
            req = req.header("authorization", format!("Bearer {}", record.info.token));
        }
        n.api.router().oneshot(req.body(Body::empty()).unwrap())
    };
    let response = get(false).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = to_bytes(response.into_body(), 8192).await.unwrap();
    let challenge: CallResponse = serde_json::from_slice(&body).unwrap();
    assert!(!challenge.ok);
    assert_eq!(challenge.error.unwrap().code, ErrorCode::AuthFailed);
    let response = get(true).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(body["pid"], record.info.pid);
    assert_eq!(body["version"], record.info.version);
    let (_, status) = n.http("app.status", json!({}), None).await;
    assert_eq!(
        status.result.unwrap()["data_root_id"],
        json!(data_root_identity(&paths.data_root).unwrap())
    );
}

#[tokio::test]
async fn live_loopback_serves_online_session_list_after_anonymous_challenge() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    let bridge = DesktopBridge::new(Arc::new(AppCore::open(paths.clone()).unwrap()));
    let server = crate::local_api::spawn_local_api_server(&paths.app_dir, bridge)
        .await
        .unwrap();
    let record = dmc_core::storage::read_api_endpoint_record(&paths.app_dir)
        .unwrap()
        .unwrap();
    let port = record.info.port;
    let exchange = |request: String| async move {
        tokio::time::timeout(std::time::Duration::from_secs(3), async move {
            let mut stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
                .await
                .unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            let (headers, body) = response.split_once("\r\n\r\n").unwrap();
            let status = headers
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap();
            (status, serde_json::from_str::<CallResponse>(body).unwrap())
        })
        .await
        .unwrap()
    };
    let (status, challenge) = exchange(format!(
        "GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    ))
    .await;
    assert_eq!(status, 401);
    assert_eq!(challenge.error.unwrap().code, ErrorCode::AuthFailed);
    assert!(record.owner_is_live().unwrap());
    let body =
        json!({"command":"ai.session_list","params":{"scope":{"kind":"global"}}}).to_string();
    let (status,reply) = exchange(format!("POST /v1/call HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",record.info.token,body.len())).await;
    assert_eq!(status, 200);
    assert_eq!(reply.result.unwrap()["sessions"], json!([]));
    server.shutdown().await.unwrap();
}
