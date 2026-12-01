//! 客户端模式探测三态区分与离线分派器复用单测（P1-17）。

use axum::{http::StatusCode, routing::get, Json, Router};
use dmc_core::storage::{generate_api_token, write_api_endpoint, ApiEndpointInfo};
use dmc_core::ErrorCode;

use super::*;

#[tokio::test]
async fn offline_calls_reuse_the_same_dispatcher() {
    let temporary = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(temporary.path().join("app"), temporary.path().join("data"));
    let cancel = CancellationToken::new();
    let client = DmcClient::connect(paths, &cancel).await.unwrap();
    assert_eq!(client.mode(), "offline");
    assert!(client.offline.get().is_none());
    client.status(cancel.clone()).await.unwrap();
    let dispatcher = client.offline.get().unwrap();
    client.status(cancel).await.unwrap();
    assert!(std::ptr::eq(dispatcher, client.offline.get().unwrap()));
}

#[tokio::test]
async fn connect_falls_back_to_offline_only_on_connection_refused_and_preserves_online_errors() {
    let cancel = CancellationToken::new();

    // 1. Stale endpoint pointing to closed loopback port (ECONNREFUSED) -> offline fallback.
    let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let tmp_refused = tempfile::tempdir().unwrap();
    let paths_refused = FsPaths::from_roots(
        tmp_refused.path().join("app"),
        tmp_refused.path().join("data"),
    );
    write_api_endpoint(
        &paths_refused.app_dir,
        &ApiEndpointInfo {
            port: closed_port,
            token: generate_api_token(),
            pid: 99999,
            version: env!("CARGO_PKG_VERSION").into(),
        },
    )
    .unwrap();
    let refused_client = DmcClient::connect(paths_refused, &cancel).await.unwrap();
    assert_eq!(refused_client.mode(), "offline");

    // 2. Online endpoint returning 401 Unauthorized -> AuthFailed (NOT offline lock error!).
    let auth_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let auth_port = auth_listener.local_addr().unwrap().port();
    let auth_task = tokio::spawn(async move {
        let app = Router::new().route("/v1/health", get(|| async { StatusCode::UNAUTHORIZED }));
        let _ = axum::serve(auth_listener, app).await;
    });
    let tmp_auth = tempfile::tempdir().unwrap();
    let paths_auth = FsPaths::from_roots(tmp_auth.path().join("app"), tmp_auth.path().join("data"));
    write_api_endpoint(
        &paths_auth.app_dir,
        &ApiEndpointInfo {
            port: auth_port,
            token: generate_api_token(),
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").into(),
        },
    )
    .unwrap();
    let auth_err = match DmcClient::connect(paths_auth, &cancel).await {
        Err(err) => err,
        Ok(_) => panic!("401 health must not enter offline mode"),
    };
    assert_eq!(auth_err.code, ErrorCode::AuthFailed);
    auth_task.abort();

    // 3. Online endpoint returning mismatched PID/version -> Conflict (NOT offline fallback!).
    let mismatch_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mismatch_port = mismatch_listener.local_addr().unwrap().port();
    let mismatch_task = tokio::spawn(async move {
        let app = Router::new().route(
            "/v1/health",
            get(|| async {
                Json(json!({
                    "ok": true,
                    "pid": 12345u32,
                    "version": "0.0.0-mismatch"
                }))
            }),
        );
        let _ = axum::serve(mismatch_listener, app).await;
    });
    let tmp_mis = tempfile::tempdir().unwrap();
    let paths_mis = FsPaths::from_roots(tmp_mis.path().join("app"), tmp_mis.path().join("data"));
    write_api_endpoint(
        &paths_mis.app_dir,
        &ApiEndpointInfo {
            port: mismatch_port,
            token: generate_api_token(),
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").into(),
        },
    )
    .unwrap();
    let mis_err = match DmcClient::connect(paths_mis, &cancel).await {
        Err(err) => err,
        Ok(_) => panic!("mismatched health must not enter offline mode"),
    };
    assert_eq!(mis_err.code, ErrorCode::Conflict);
    mismatch_task.abort();
}

#[test]
fn stale_birth_time_and_legacy_discovery_records() {
    use dmc_core::storage::{read_api_endpoint_record, ApiEndpoint};

    let temp = tempfile::tempdir().unwrap();
    let info = ApiEndpointInfo {
        pid: std::process::id(),
        port: 1,
        version: "test".into(),
        token: generate_api_token(),
    };
    let legacy: ApiEndpoint = serde_json::from_value(serde_json::to_value(&info).unwrap()).unwrap();
    assert_eq!(legacy.process_birth_ns, None);
    write_api_endpoint(temp.path(), &info).unwrap();
    let mut record = read_api_endpoint_record(temp.path()).unwrap().unwrap();
    assert!(record.owner_is_live().unwrap());
    record.process_birth_ns = Some(record.process_birth_ns.unwrap() + 1);
    assert_eq!(
        record.owner_is_live().unwrap_err().code,
        ErrorCode::Conflict
    );
}

#[tokio::test]
async fn explicit_other_data_root_cannot_dispatch_to_the_running_desktop() {
    let temporary = tempfile::tempdir().unwrap();
    let running = FsPaths::from_roots(
        temporary.path().join("app"),
        temporary.path().join("running"),
    );
    let core = AppCore::open(running.clone()).unwrap();
    let dispatcher = CommandDispatcher::new(core, DispatchChannel::DesktopUi);
    let server =
        crate::local_api::spawn_local_api_server(&running.app_dir, std::sync::Arc::new(dispatcher))
            .await
            .unwrap();
    let wrong = FsPaths::from_roots(running.app_dir.clone(), temporary.path().join("other"));
    std::fs::create_dir(&wrong.data_root).unwrap();
    let cancel = CancellationToken::new();
    let error = DmcClient::connect(wrong, &cancel).await.err().unwrap();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert_eq!(
        DmcClient::connect(running, &cancel).await.unwrap().mode(),
        "online"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn authenticated_status_matches_canonical_root_and_rejects_unknown_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(tmp.path().join("app"), tmp.path().join("data"));
    let core = AppCore::open(paths.clone()).unwrap();
    let dispatch = CommandDispatcher::new(core, DispatchChannel::LocalHttpApi);
    let status = dispatch
        .dispatch(
            CallRequest {
                command: "app.status".into(),
                params: json!({}),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    Online::verify_root(&paths.data_root.join("."), &status).unwrap();
    assert_eq!(
        Online::verify_root(tmp.path(), &status).unwrap_err().code,
        ErrorCode::Conflict
    );
    assert_eq!(
        Online::verify_root(&paths.data_root, &json!({}))
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
}
