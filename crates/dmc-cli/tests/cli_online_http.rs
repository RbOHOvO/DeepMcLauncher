//! 在真实回环监听器上验证 HTTP 三道门、CLI 转发、SSE 和端点生命周期。

use std::future::Future;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dmc_cli::local_api::{spawn_local_api_server, LocalApiHandle};
use dmc_core::storage::{read_api_endpoint, FsPaths};
use dmc_core::{
    AppCore, CommandDispatcher, DispatchChannel, DmcEventEnvelope, DmcResult, L3ApprovalHandler,
    L3ApprovalRequest, L3Decision,
};
use futures_util::StreamExt;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;

const LIMIT: Duration = Duration::from_secs(10);

struct Fixture {
    _tmp: TempDir,
    paths: FsPaths,
    core: AppCore,
    server: LocalApiHandle,
    http: Client,
}

impl Fixture {
    async fn open(approval: Option<Arc<dyn L3ApprovalHandler>>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let paths = FsPaths::from_roots(tmp.path().join("app"), tmp.path().join("data"));
        let core = AppCore::open(paths.clone()).unwrap();
        let mut dispatcher = CommandDispatcher::new(core.clone(), DispatchChannel::DesktopUi);
        if let Some(approval) = approval {
            dispatcher = dispatcher.with_l3_approval_handler(approval);
        }
        let server = spawn_local_api_server(&paths.app_dir, Arc::new(dispatcher))
            .await
            .unwrap();
        let http = Client::builder().no_proxy().timeout(LIMIT).build().unwrap();
        Self {
            _tmp: tmp,
            paths,
            core,
            server,
            http,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.server.endpoint().port)
    }

    fn cli(&self, args: &[&str]) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dmc"));
        command
            .kill_on_drop(true)
            .arg("--app-dir")
            .arg(&self.paths.app_dir)
            .arg("--data-root")
            .arg(&self.paths.data_root)
            .args(args);
        command
    }

    async fn output(&self, args: &[&str], exit: i32) -> Value {
        let output = tokio::time::timeout(LIMIT, self.cli(args).output())
            .await
            .unwrap()
            .unwrap();
        check_output(output, exit)
    }
}

fn check_output(output: Output, exit: i32) -> Value {
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(stdout.lines().count(), 1, "{stdout:?}");
    let body: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(body["ok"], exit == 0);
    body
}

#[tokio::test]
async fn all_three_gates_require_a_non_browser_bearer_and_never_forward_decisions() {
    let fixture = Fixture::open(None).await;
    let info = read_api_endpoint(&fixture.paths.app_dir).unwrap().unwrap();
    assert_eq!(&info, fixture.server.endpoint());
    assert_eq!(info.token.len(), 64);
    assert!(info.token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(fixture.paths.app_dir.join("run/api.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let authorized = fixture
        .http
        .get(fixture.url("/v1/health"))
        .bearer_auth(&info.token);
    let health = authorized.try_clone().unwrap().send().await.unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    let body: Value = health.json().await.unwrap();
    assert_eq!(
        body,
        json!({"ok":true, "version":info.version, "pid":info.pid})
    );
    for header in ["origin", "sec-fetch-site"] {
        let response = authorized
            .try_clone()
            .unwrap()
            .header(header, "browser")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response.json::<Value>().await.unwrap()["ok"], false);
    }
    for request in [
        fixture.http.get(fixture.url("/v1/health")),
        fixture
            .http
            .get(fixture.url("/v1/events"))
            .bearer_auth("incorrect"),
        fixture
            .http
            .post(fixture.url("/v1/call"))
            .bearer_auth("b".repeat(64)),
    ] {
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["code"],
            "AUTH_FAILED"
        );
    }
    for method in [
        "ai.approve",
        "approval.resolve",
        "internal.resolve_approval",
        "ui.confirm_l3",
    ] {
        let response = fixture
            .http
            .post(fixture.url("/v1/call"))
            .bearer_auth(&info.token)
            .json(&json!({"command":method}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["code"],
            "APPROVAL_DENIED"
        );
    }
    let malformed = fixture
        .http
        .post(fixture.url("/v1/call"))
        .bearer_auth(&info.token)
        .header("content-type", "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        malformed.json::<Value>().await.unwrap()["error"]["code"],
        "INVALID_PARAMS"
    );
    let absent = fixture
        .http
        .post(fixture.url("/v1/approval"))
        .bearer_auth(&info.token)
        .send()
        .await
        .unwrap();
    assert_eq!(absent.status(), StatusCode::NOT_FOUND);

    fixture.server.shutdown().await.unwrap();
    assert!(read_api_endpoint(&fixture.paths.app_dir).unwrap().is_none());
}

#[derive(Default)]
struct Deny(Mutex<Vec<L3ApprovalRequest>>);

// 与核心 async_trait 定义的 ABI 一致，无需新增测试依赖。
impl L3ApprovalHandler for Deny {
    fn request_approval<'a, 'async_trait>(
        &'a self,
        request: L3ApprovalRequest,
    ) -> Pin<Box<dyn Future<Output = DmcResult<L3Decision>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.0.lock().unwrap().push(request);
            Ok(L3Decision::Denied)
        })
    }
}

#[tokio::test]
async fn cli_forwards_while_desktop_owns_the_lock_and_l3_has_no_client_override() {
    let approval = Arc::new(Deny::default());
    let fixture = Fixture::open(Some(approval.clone())).await;
    assert_eq!(
        fixture.output(&["status"], 0).await["result"]["mode"],
        "online"
    );
    let args = [
        "instance",
        "create",
        "--id",
        "online",
        "--name",
        "Online",
        "--mc-version",
        "1.21.1",
    ];
    assert_eq!(fixture.output(&args, 0).await["result"]["id"], "online");
    assert_eq!(fixture.core.load_instance("online").unwrap().name, "Online");

    let injected = r#"{"instance_id":"online","fixed_timeout_secs":600,"approved":true}"#;
    assert_eq!(
        fixture
            .output(&["call", "instance.delete", "--json", injected], 2)
            .await["error"]["code"],
        "INVALID_PARAMS"
    );
    assert!(approval.0.lock().unwrap().is_empty());
    assert_eq!(
        fixture
            .output(&["instance", "delete", "online", "--timeout", "120"], 4)
            .await["error"]["code"],
        "APPROVAL_DENIED"
    );
    assert!(fixture.core.load_instance("online").is_ok());
    let requests = approval.0.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].channel, DispatchChannel::LocalHttpApi);
    assert_eq!(requests[0].fixed_timeout_secs, 60);
}

async fn wait_for_subscribers(core: &AppCore, expected: usize) {
    tokio::time::timeout(LIMIT, async {
        while core.events().receiver_count() < expected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn sse_filters_topics_and_cli_writes_each_event_as_a_json_line() {
    let fixture = Fixture::open(None).await;
    let mut child = fixture
        .cli(&["events", "--topic", "mc.log_batch,task.progress_batch"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = tokio::io::BufReader::new(child.stdout.take().unwrap());
    wait_for_subscribers(&fixture.core, 1).await;
    let interesting = [
        (
            "mc.log_batch",
            json!({"lines":["first","line with a\nnewline"]}),
        ),
        ("task.progress_batch", json!({"complete":true})),
    ];
    fixture
        .core
        .events()
        .publish(DmcEventEnvelope::new("mc.process_state", json!(null)));
    for (topic, payload) in &interesting {
        fixture
            .core
            .events()
            .publish(DmcEventEnvelope::new(*topic, payload.clone()));
    }
    for (topic, payload) in interesting {
        use tokio::io::AsyncBufReadExt;
        let mut line = String::new();
        tokio::time::timeout(LIMIT, reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap(),
            json!({"topic":topic,"payload":payload})
        );
    }
    fixture.server.shutdown().await.unwrap();
    assert!(tokio::time::timeout(LIMIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

#[tokio::test]
async fn sse_reports_broadcast_lag_and_closes_on_server_drop() {
    let fixture = Fixture::open(None).await;
    let response = fixture
        .http
        .get(fixture.url("/v1/events?topics=mc.log_batch"))
        .bearer_auth(&fixture.server.endpoint().token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(fixture.core.events().receiver_count(), 1);
    // 单线程运行时中先发布完整突发，再让 SSE 任务继续读取。
    for sequence in 0..4096 {
        fixture.core.events().publish(DmcEventEnvelope::new(
            "mc.log_batch",
            json!({"sequence":sequence,"dropped_frames":2}),
        ));
    }
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    loop {
        let chunk = tokio::time::timeout(LIMIT, stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        buffer.extend_from_slice(&chunk);
        if buffer.windows(2).any(|bytes| bytes == b"\n\n") {
            break;
        }
    }
    let mut frame = String::new();
    BufReader::new(buffer.as_slice())
        .read_line(&mut frame)
        .unwrap();
    let frame: Value = serde_json::from_str(frame.strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(frame["topic"], "mc.log_batch");
    assert_eq!(frame["payload"]["dropped_frames"], 2);
    assert_eq!(frame["payload"]["sequence"], 4095);
    assert!(frame["dropped_frames"].as_u64().unwrap() > 0);

    let endpoint: PathBuf = fixture.paths.app_dir.join("run/api.json");
    drop(fixture.server);
    assert!(!endpoint.exists());
}

#[tokio::test]
async fn router_without_tcp_exercises_gates_and_sse_fanout() {
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use dmc_cli::local_api::{build_local_api_router, LocalApiState};
    use dmc_core::storage::{generate_api_token, ApiEndpointInfo};

    async fn send<R: axum::ServiceExt<Request<Body>>>(
        mut router: R,
        request: Request<Body>,
    ) -> R::Response {
        match router.call(request).await {
            Ok(response) => response,
            Err(_) => panic!("路由服务失败"),
        }
    }

    let core = AppCore::with_defaults();
    let token = generate_api_token();
    let state = LocalApiState::new(
        Arc::new(CommandDispatcher::new(
            core.clone(),
            DispatchChannel::DesktopUi,
        )),
        ApiEndpointInfo {
            port: 1,
            token: token.clone(),
            pid: 12,
            version: "test".into(),
        },
    );
    let router = build_local_api_router(state);
    let request = || Request::builder().header("authorization", format!("Bearer {token}"));
    for header in ["origin", "sec-fetch-site"] {
        let browser = request()
            .uri("/v1/health")
            .header(header, "present")
            .body(Body::empty())
            .unwrap();
        let response = send(router.clone(), browser).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let no_auth = Request::builder()
        .uri("/v1/health")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(router.clone(), no_auth).await.status(),
        StatusCode::UNAUTHORIZED
    );

    for (command, code) in [
        ("ai.approve", StatusCode::FORBIDDEN),
        ("app.status", StatusCode::OK),
    ] {
        let call = request()
            .method("POST")
            .uri("/v1/call")
            .header("content-type", "application/json")
            .body(Body::from(json!({"command":command}).to_string()))
            .unwrap();
        let response = send(router.clone(), call).await;
        assert_eq!(response.status(), code);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["ok"],
            code == StatusCode::OK
        );
    }

    let events = request()
        .uri("/v1/events?topics=mc.log_batch")
        .body(Body::empty())
        .unwrap();
    let response = send(router, events).await;
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let published = 2 * dmc_core::EventBus::DEFAULT_CAPACITY;
    for sequence in 0..published {
        core.events().publish(DmcEventEnvelope::new(
            "mc.log_batch",
            json!({"sequence":sequence}),
        ));
    }
    core.events()
        .publish(DmcEventEnvelope::new("mc.process_state", json!(null)));
    let mut stream = response.into_body().into_data_stream();
    let bytes = tokio::time::timeout(LIMIT, stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let line = std::str::from_utf8(&bytes).unwrap().trim();
    let frame: Value = serde_json::from_str(line.strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(frame["topic"], "mc.log_batch");
    assert_eq!(frame["payload"]["sequence"], published - 1);
    assert_eq!(frame["dropped_frames"], published - 1);
}

#[tokio::test]
async fn cli_events_obeys_its_wait_deadline() {
    let fixture = Fixture::open(None).await;
    let error = fixture
        .output(&["events", "--topic", "mc.log_batch", "--timeout", "1"], 1)
        .await;
    assert_eq!(error["error"]["code"], "CANCELLED");
    assert!(error["error"]["message"].as_str().unwrap().contains("超时"));
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn cli_events_terminates_on_timeout_even_when_stdout_pipe_is_blocked() {
    let fixture = Fixture::open(None).await;
    let mut child = fixture
        .cli(&["events", "--topic", "mc.log_batch", "--timeout", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Hold `_held_stdout` without ever reading so the OS pipe buffer fills and blocks writes!
    let _held_stdout = child.stdout.take().unwrap();
    let mut held_stderr = child.stderr.take().unwrap();
    wait_for_subscribers(&fixture.core, 1).await;
    let big_line = "x".repeat(4096);
    for seq in 0..512 {
        fixture.core.events().publish(DmcEventEnvelope::new(
            "mc.log_batch",
            json!({ "seq": seq, "lines": [&big_line, &big_line] }),
        ));
    }
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("CLI events must not hang when stdout pipe is full")
        .unwrap();
    assert_eq!(status.code(), Some(1));
    let mut err_buf = String::new();
    tokio::io::AsyncReadExt::read_to_string(&mut held_stderr, &mut err_buf)
        .await
        .unwrap();
    let err_json: Value = serde_json::from_str(err_buf.trim()).unwrap();
    assert_eq!(err_json["error"]["code"], "CANCELLED");
    fixture.server.shutdown().await.unwrap();
}
