//! 发现桌面回环端点，在线转发调用或离线持锁直调核心，并接收 SSE。

use std::path::PathBuf;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use dmc_core::storage::{read_api_endpoint, ApiEndpointInfo, ConfigStore, FsPaths};
use dmc_core::{
    AppCore, CallRequest, CallResponse, CommandDispatcher, DispatchChannel, DmcError, DmcResult,
};

const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_EVENT_BYTES: usize = 16 * 1024 * 1024;

/// 按命令行、环境变量和核心默认配置的顺序解析双根目录。
pub fn resolve_paths(app_dir: Option<PathBuf>, data_root: Option<PathBuf>) -> DmcResult<FsPaths> {
    let app_dir = app_dir.or_else(|| std::env::var_os("DMC_APP_DIR").map(PathBuf::from));
    let data_root = data_root.or_else(|| std::env::var_os("DMC_DATA_ROOT").map(PathBuf::from));
    match (app_dir, data_root) {
        (None, None) => FsPaths::detect(),
        (None, Some(data_root)) => Ok(FsPaths::from_roots(FsPaths::detect()?.app_dir, data_root)),
        (Some(app_dir), Some(data_root)) => Ok(FsPaths::from_roots(app_dir, data_root)),
        (Some(app_dir), None) => {
            let configured = ConfigStore::new(&app_dir).load()?.data_root;
            let data_root = match configured {
                Some(path) => path,
                None => FsPaths::detect()?.data_root,
            };
            Ok(FsPaths::from_roots(app_dir, data_root))
        }
    }
}

/// 根据桌面端是否可达选择在线转发或离线持锁执行。
pub struct DmcClient {
    paths: FsPaths,
    online: Option<Online>,
    offline: OnceCell<CommandDispatcher>,
}

struct Online {
    http: Client,
    endpoint: ApiEndpointInfo,
}

#[derive(Deserialize)]
struct Health {
    ok: bool,
    pid: u32,
    version: String,
}

impl DmcClient {
    /// 探测应用目录发布的回环端点，连接失败时准备离线模式。
    pub async fn connect(paths: FsPaths, cancel: &CancellationToken) -> DmcResult<Self> {
        let online = match read_api_endpoint(&paths.app_dir)? {
            Some(endpoint) if endpoint.port != 0 => {
                let http = Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .connect_timeout(HEALTH_TIMEOUT)
                    .build()
                    .map_err(|_| DmcError::internal("无法构造本机 HTTP 客户端。"))?;
                let online = Online { http, endpoint };
                let ready = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(cancelled()),
                    ready = online.healthy() => ready,
                };
                ready.then_some(online)
            }
            _ => None,
        };
        Ok(Self {
            paths,
            online,
            offline: OnceCell::new(),
        })
    }

    /// 返回探测到的 CLI 运行模式。
    pub fn mode(&self) -> &'static str {
        if self.online.is_some() {
            "online"
        } else {
            "offline"
        }
    }

    /// 查询当前执行端的版本与能力快照。
    pub async fn status(&self, cancel: CancellationToken) -> DmcResult<Value> {
        let caps = self
            .call(
                CallRequest {
                    command: "app.status".into(),
                    params: json!({}),
                    confirm_token: None,
                },
                cancel,
            )
            .await?;
        let version = self
            .online
            .as_ref()
            .map_or(env!("CARGO_PKG_VERSION"), |session| {
                session.endpoint.version.as_str()
            });
        Ok(json!({"version": version, "mode": self.mode(), "capabilities": caps}))
    }

    /// 在已选定的执行端处理指令，连接在发出调用后断开时保留失败结果。
    pub async fn call(&self, request: CallRequest, cancel: CancellationToken) -> DmcResult<Value> {
        if let Some(online) = &self.online {
            return tokio::select! {
                biased;
                () = cancel.cancelled() => Err(cancelled()),
                response = online.call(request) => response,
            };
        }
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let dispatcher = self.offline.get_or_try_init(|| self.open_offline()).await?;
        dispatcher.dispatch(request, cancel).await
    }

    async fn open_offline(&self) -> DmcResult<CommandDispatcher> {
        let paths = self.paths.clone();
        let core = tokio::task::spawn_blocking(move || AppCore::open(paths))
            .await
            .map_err(|_| DmcError::internal("离线核心初始化任务异常结束。"))??;
        Ok(CommandDispatcher::new(core, DispatchChannel::OfflineCli))
    }

    /// 在线接收指定频道的 SSE JSON 帧，每帧交给调用方一次。
    pub async fn events(
        &self,
        topics: Option<&str>,
        cancel: &CancellationToken,
        emit: impl FnMut(Value) -> DmcResult<()>,
    ) -> DmcResult<()> {
        let online = self
            .online
            .as_ref()
            .ok_or_else(|| DmcError::gui_not_connected("请先打开桌面端以订阅事件。"))?;
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(cancelled()),
            result = online.events(topics, emit) => result,
        }
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;

impl Online {
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.endpoint.port)
    }

    async fn healthy(&self) -> bool {
        let response = self
            .http
            .get(self.url("/v1/health"))
            .bearer_auth(&self.endpoint.token)
            .timeout(HEALTH_TIMEOUT)
            .send()
            .await;
        let Ok(response) = response.and_then(reqwest::Response::error_for_status) else {
            return false;
        };
        response.json::<Health>().await.is_ok_and(|health| {
            health.ok && health.pid == self.endpoint.pid && health.version == self.endpoint.version
        })
    }

    async fn call(&self, request: CallRequest) -> DmcResult<Value> {
        let response = self
            .http
            .post(self.url("/v1/call"))
            .bearer_auth(&self.endpoint.token)
            .json(&request)
            .send()
            .await
            .map_err(|_| DmcError::network("本机调用连接中断，请检查桌面端运行状态。"))?;
        let body: CallResponse = response
            .json()
            .await
            .map_err(|_| DmcError::network("本机 API 返回了无效的调用响应。"))?;
        if body.ok {
            Ok(body.result.unwrap_or(Value::Null))
        } else {
            Err(body
                .error
                .unwrap_or_else(|| DmcError::network("本机 API 未提供错误详情。")))
        }
    }

    async fn events(
        &self,
        topics: Option<&str>,
        mut emit: impl FnMut(Value) -> DmcResult<()>,
    ) -> DmcResult<()> {
        let mut request = self
            .http
            .get(self.url("/v1/events"))
            .bearer_auth(&self.endpoint.token);
        if let Some(topics) = topics {
            request = request.query(&[("topics", topics)]);
        }
        let response = request
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| DmcError::network("无法打开桌面事件流。"))?;
        if !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|media| media.split(';').next() == Some("text/event-stream"))
        {
            return Err(DmcError::network("本机 API 未返回 SSE 事件流。"));
        }
        let mut stream = response.bytes_stream();
        let mut frame = SseFrame::default();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| DmcError::network("桌面事件流连接中断。"))?;
            for segment in chunk.split_inclusive(|&byte| byte == b'\n') {
                if let Some(event) = frame.push(segment)? {
                    emit(event)?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct SseFrame {
    line: Vec<u8>,
    data: Vec<u8>,
}

impl SseFrame {
    fn push(&mut self, segment: &[u8]) -> DmcResult<Option<Value>> {
        if self.line.len() + self.data.len() + segment.len() > MAX_EVENT_BYTES {
            return Err(DmcError::network("SSE 事件帧超过客户端大小限制。"));
        }
        self.line.extend_from_slice(segment);
        if !segment.ends_with(b"\n") {
            return Ok(None);
        }
        let line = &self.line[..self.line.len() - 1];
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let event = if line.is_empty() && !self.data.is_empty() {
            let frame = std::mem::take(&mut self.data);
            Some(
                serde_json::from_slice(&frame)
                    .map_err(|_| DmcError::network("SSE 数据不是有效 JSON。"))?,
            )
        } else {
            if let Some(data) = line.strip_prefix(b"data:") {
                self.data
                    .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                self.data.push(b'\n');
            }
            None
        };
        self.line.clear();
        Ok(event)
    }
}

fn cancelled() -> DmcError {
    DmcError::cancelled("已取消命令行等待。")
}
