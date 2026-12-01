//! 管理受 Bearer 保护的回环端点、命令派发和发现文件。

mod sse;

use axum::extract::{rejection::JsonRejection, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dmc_ai::DesktopBridge;
use dmc_core::storage::{
    generate_api_token, read_api_endpoint, remove_api_endpoint_if_pid, write_api_endpoint,
    ApiEndpointInfo,
};
use dmc_core::{
    is_forbidden_http_command, CallRequest, CallResponse, CommandDispatcher, DmcError, DmcResult,
};
use serde_json::{json, Value};
use std::future::IntoFuture;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

static ENDPOINT_LIFECYCLE: Mutex<()> = Mutex::new(());

/// 路由共享的指令调度、端点凭据与关闭信号。
#[derive(Clone)]
struct LocalApiState {
    bridge: DesktopBridge,
    dispatcher: Arc<CommandDispatcher>,
    endpoint: Arc<ApiEndpointInfo>,
    shutdown: CancellationToken,
    tasks: TaskTracker,
    active_work: crate::lifecycle::ActiveWork,
}

impl LocalApiState {
    /// 共享桌面桥接派生的 HTTP 调度器，发布端点前登记脱敏口令。
    fn new(bridge: DesktopBridge, endpoint: ApiEndpointInfo) -> Self {
        let dispatcher = bridge.local_http_dispatcher();
        bridge
            .core()
            .redactor()
            .register("api_token", &endpoint.token);
        Self {
            bridge,
            dispatcher,
            endpoint: Arc::new(endpoint),
            shutdown: CancellationToken::new(),
            tasks: TaskTracker::new(),
            active_work: Default::default(),
        }
    }
}

/// 创建包含健康检查、命令调用和 SSE 的受保护路由。
fn build_local_api_router(state: LocalApiState) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/call", post(call))
        .route("/v1/events", get(sse::events))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn_with_state(state.clone(), authorize))
        .with_state(state)
}

async fn authorize(State(state): State<LocalApiState>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    if headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site") {
        return failure(
            StatusCode::FORBIDDEN,
            DmcError::approval_denied("拒绝浏览器发起的本机请求。"),
        );
    }
    if !authenticated(headers, state.endpoint.token.as_bytes()) {
        return failure(
            StatusCode::UNAUTHORIZED,
            DmcError::auth_failed("本机 API 口令缺失或无效。"),
        );
    }
    tokio::select! {
        biased;
        () = state.shutdown.cancelled() => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            DmcError::cancelled("本机 API 正在关闭。"),
        ),
        response = next.run(request) => response,
    }
}

fn authenticated(headers: &HeaderMap, expected: &[u8]) -> bool {
    let values = headers.get_all(header::AUTHORIZATION);
    let mut values = values.iter();
    let Some(token) = values
        .next()
        .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
    else {
        return false;
    };
    if expected.len() != 64 || values.next().is_some() || token.len() != expected.len() {
        return false;
    }
    let mut difference = 0;
    for (&provided, &expected) in token.iter().zip(expected) {
        difference |= std::hint::black_box(provided ^ expected);
    }
    difference == 0
}

async fn health(State(state): State<LocalApiState>) -> Json<Value> {
    Json(json!({"ok": true, "version": state.endpoint.version, "pid": state.endpoint.pid}))
}

async fn call(
    State(state): State<LocalApiState>,
    request: Result<Json<CallRequest>, JsonRejection>,
) -> Response {
    let Json(request) = match request {
        Ok(request) => request,
        Err(_) => {
            return failure(
                StatusCode::BAD_REQUEST,
                DmcError::invalid_params("请求必须是合法的 JSON 调用信封。"),
            )
        }
    };
    if is_approval_decision(&request.command) {
        return failure(
            StatusCode::FORBIDDEN,
            DmcError::approval_denied("审批决议只能由桌面界面提交。"),
        );
    }
    let cancel = state.shutdown.child_token();
    let _disconnect = cancel.clone().drop_guard();
    // 断线时通知任务取消，已进入提交阶段的核心事务仍可完成。
    let work = crate::lifecycle::WorkGuard::register(&state.active_work, &request.command);
    let task = state.tasks.spawn(async move {
        let _work = work;
        if request.command.starts_with("ai.") {
            state.bridge.invoke_desktop(request, cancel).await
        } else {
            state.dispatcher.dispatch(request, cancel).await
        }
    });
    let response = match task.await {
        Ok(Ok(value)) => CallResponse::success(value),
        Ok(Err(error)) => CallResponse::failure(error),
        Err(_) => CallResponse::failure(DmcError::internal("本机命令任务异常结束。")),
    };
    Json(response).into_response()
}

fn is_approval_decision(command: &str) -> bool {
    // Normalize only for denial. Dispatch always uses the exact registered command.
    let name: String = command
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    is_forbidden_http_command(&name) || ["feedback", "l3"].iter().any(|part| name.contains(part))
}

fn failure(status: StatusCode, error: DmcError) -> Response {
    (status, Json(CallResponse::failure(error))).into_response()
}

/// 持有发现文件，关闭时先撤销入口，再等待服务和已派发的核心任务收尾。
pub(super) struct LocalApiHandle {
    state: LocalApiState,
    app_dir: PathBuf,
}

impl LocalApiHandle {
    // 调用方已经绑定随机端口，且 dispatcher 持有 AppCore 的跨进程排他锁。
    pub(super) fn publish(app_dir: &Path, bridge: DesktopBridge, port: u16) -> DmcResult<Self> {
        let endpoint = ApiEndpointInfo {
            port,
            token: generate_api_token(),
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").into(),
        };
        let state = LocalApiState::new(bridge, endpoint);
        {
            let _guard = ENDPOINT_LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
            write_api_endpoint(app_dir, &state.endpoint)?;
        }
        Ok(Self {
            state,
            app_dir: app_dir.to_owned(),
        })
    }

    pub(super) fn router(&self) -> Router {
        build_local_api_router(self.state.clone())
    }

    pub(super) fn active_work(&self) -> crate::lifecycle::ActiveWork {
        self.state.active_work.clone()
    }

    pub(super) fn cancel(&self) {
        self.state.shutdown.cancel();
    }

    fn stop(&self) -> DmcResult<()> {
        self.state.shutdown.cancel();
        self.state.tasks.close();
        cleanup_endpoint(&self.app_dir, &self.state.endpoint)
    }

    pub(super) async fn shutdown(self) -> DmcResult<()> {
        let cleanup = self.stop();
        self.state.tasks.wait().await;
        cleanup
    }
}

impl Drop for LocalApiHandle {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            tracing::warn!(code = error.code.as_str(), "清理本机端点失败");
        }
    }
}

pub(super) async fn spawn_local_api_server(
    app_dir: &Path,
    bridge: DesktopBridge,
) -> DmcResult<LocalApiHandle> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let handle = LocalApiHandle::publish(app_dir, bridge, listener.local_addr()?.port())?;
    let router = handle.router();
    let shutdown = handle.state.shutdown.clone();
    let endpoint = Arc::clone(&handle.state.endpoint);
    let dir = app_dir.to_owned();
    handle.state.tasks.spawn(async move {
        let server = axum::serve(listener, router)
            .with_graceful_shutdown(shutdown.clone().cancelled_owned())
            .into_future();
        tokio::pin!(server);
        tokio::select! {
            result = &mut server => {
                if result.is_err() {
                    tracing::error!("本机 API 监听任务异常退出");
                }
            }
            () = shutdown.cancelled() => {
                // 慢连接的响应排空有时限，核心提交任务仍单独由 TaskTracker 等待。
                if tokio::time::timeout(Duration::from_secs(2), server).await.is_err() {
                    tracing::warn!("本机 API 连接排空超时");
                }
            }
        }
        shutdown.cancel();
        if let Err(error) = cleanup_endpoint(&dir, &endpoint) {
            tracing::warn!(code = error.code.as_str(), "撤销本机端点失败");
        }
    });
    Ok(handle)
}

fn cleanup_endpoint(app_dir: &Path, endpoint: &ApiEndpointInfo) -> DmcResult<()> {
    let _guard = ENDPOINT_LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    // 同一 PID 重启监听时，旧句柄不能删除新口令。
    if read_api_endpoint(app_dir)?.as_ref() == Some(endpoint) {
        remove_api_endpoint_if_pid(app_dir, endpoint.pid)?;
    }
    Ok(())
}
