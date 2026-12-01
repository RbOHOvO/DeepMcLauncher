//! 桌面进程内嵌的回环 HTTP/SSE 服务，统一校验调用来源与 Bearer 口令。

mod events;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::extract::rejection::JsonRejection;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use dmc_core::storage::{
    generate_api_token, read_api_endpoint, remove_api_endpoint_if_pid, write_api_endpoint,
    ApiEndpointInfo,
};
use dmc_core::{
    is_forbidden_http_command, CallRequest, CallResponse, CommandDispatcher, DispatchChannel,
    DmcError, DmcResult,
};

static ENDPOINT_LIFECYCLE: Mutex<()> = Mutex::new(());

/// 路由共享的指令调度、端点凭据与关闭信号。
#[derive(Clone)]
pub struct LocalApiState {
    dispatcher: Arc<CommandDispatcher>,
    endpoint: Arc<ApiEndpointInfo>,
    shutdown: CancellationToken,
    tasks: TaskTracker,
}

impl LocalApiState {
    /// 使用指定端点构造路由状态，并将所有调用标记为本机 HTTP 渠道。
    pub fn new(dispatcher: Arc<CommandDispatcher>, endpoint: ApiEndpointInfo) -> Self {
        dispatcher
            .core()
            .redactor()
            .register("api_token", &endpoint.token);
        Self {
            dispatcher: Arc::new(dispatcher.for_channel(DispatchChannel::LocalHttpApi)),
            endpoint: Arc::new(endpoint),
            shutdown: CancellationToken::new(),
            tasks: TaskTracker::new(),
        }
    }
}

/// 创建包含健康检查、命令调用和 SSE 的受保护路由。
pub fn build_local_api_router(state: LocalApiState) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/call", post(call))
        .route("/v1/events", get(events::events))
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
    let Ok(Json(request)) = request else {
        return failure(
            StatusCode::BAD_REQUEST,
            DmcError::invalid_params("请求必须是合法的 JSON 调用信封。"),
        );
    };
    let name = request.command.to_ascii_lowercase();
    if is_forbidden_http_command(&name)
        || ["resolve_l3", "resolve_feedback", "resolve_ai_feedback"]
            .iter()
            .any(|part| name.contains(part))
    {
        return failure(
            StatusCode::FORBIDDEN,
            DmcError::approval_denied("审批决议只能由桌面界面提交。"),
        );
    }
    let cancel = state.shutdown.child_token();
    let _disconnect = cancel.clone().drop_guard();
    // 断线时通知任务取消，已进入提交阶段的核心事务仍可完成。
    let task = state
        .tasks
        .spawn(async move { state.dispatcher.dispatch(request, cancel).await });
    let response = match task.await {
        Ok(Ok(value)) => CallResponse::success(value),
        Ok(Err(error)) => CallResponse::failure(error),
        Err(_) => CallResponse::failure(DmcError::internal("本机命令任务异常结束。")),
    };
    Json(response).into_response()
}

fn failure(status: StatusCode, error: DmcError) -> Response {
    (status, Json(CallResponse::failure(error))).into_response()
}

/// 已发布的回环服务句柄，关闭时撤销发现文件并终止事件流。
pub struct LocalApiHandle {
    app_dir: PathBuf,
    endpoint: Arc<ApiEndpointInfo>,
    shutdown: CancellationToken,
    task: Option<JoinHandle<DmcResult<()>>>,
}

impl LocalApiHandle {
    /// 查看当前服务发布的端点。
    pub fn endpoint(&self) -> &ApiEndpointInfo {
        &self.endpoint
    }

    /// 撤销端点、取消在途任务并等待服务退出。
    pub async fn shutdown(mut self) -> DmcResult<()> {
        let cleanup = self.stop();
        let served = match self.task.take() {
            Some(task) => task
                .await
                .map_err(|_| DmcError::internal("本机 API 服务任务异常结束。"))?,
            None => Ok(()),
        };
        cleanup.and(served)
    }

    fn stop(&self) -> DmcResult<()> {
        self.shutdown.cancel();
        cleanup_endpoint(&self.app_dir, &self.endpoint)
    }
}

impl Drop for LocalApiHandle {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// 绑定随机回环端口并用核心的私有文件机制发布端点。
pub async fn spawn_local_api_server(
    app_dir: &Path,
    dispatcher: Arc<CommandDispatcher>,
) -> DmcResult<LocalApiHandle> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = ApiEndpointInfo {
        port: listener.local_addr()?.port(),
        token: generate_api_token(),
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").into(),
    };
    {
        let _guard = ENDPOINT_LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
        write_api_endpoint(app_dir, &endpoint)?;
    }
    let state = LocalApiState::new(dispatcher, endpoint);
    let app_dir = app_dir.to_owned();
    let shutdown = state.shutdown.clone();
    let endpoint = state.endpoint.clone();
    let task = tokio::spawn(serve(listener, state, app_dir.clone()));
    Ok(LocalApiHandle {
        app_dir,
        endpoint,
        shutdown,
        task: Some(task),
    })
}

async fn serve(listener: TcpListener, state: LocalApiState, app_dir: PathBuf) -> DmcResult<()> {
    let result = axum::serve(listener, build_local_api_router(state.clone()))
        .with_graceful_shutdown(state.shutdown.clone().cancelled_owned())
        .await;
    state.shutdown.cancel();
    state.tasks.close();
    state.tasks.wait().await;
    cleanup_endpoint(&app_dir, &state.endpoint)?;
    result.map_err(Into::into)
}

fn cleanup_endpoint(app_dir: &Path, endpoint: &ApiEndpointInfo) -> DmcResult<()> {
    let _guard = ENDPOINT_LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    // 同一 PID 若替换过监听器，旧句柄也不能清除新端点。
    if read_api_endpoint(app_dir)?.as_ref() == Some(endpoint) {
        remove_api_endpoint_if_pid(app_dir, endpoint.pid)?;
    }
    Ok(())
}
