//! 发现桌面回环端点，严格区分离线条件与在线故障，支持转发调用与有界取消 SSE。

use std::path::PathBuf;

use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::{mpsc, OnceCell};
use tokio_util::sync::CancellationToken;

use dmc_core::storage::{read_api_endpoint_record, ConfigStore, FsPaths};
use dmc_core::{AppCore, CallRequest, CommandDispatcher, DispatchChannel, DmcError, DmcResult};

mod online;
use online::Online;

#[path = "sse_frame.rs"]
mod sse_frame;
use sse_frame::SseFrame;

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

impl DmcClient {
    /// 探测应用目录发布的回环端点：仅缺端点或连接被拒绝进入离线模式，鉴权/超时/协议错误原样返回（P1-17）。
    pub async fn connect(paths: FsPaths, cancel: &CancellationToken) -> DmcResult<Self> {
        Self::connect_for_root(paths, true, cancel).await
    }

    /// A CLI without a root override follows the running desktop until its next restart.
    pub async fn connect_for_root(
        paths: FsPaths,
        verify_root: bool,
        cancel: &CancellationToken,
    ) -> DmcResult<Self> {
        let app_dir = paths.app_dir.clone();
        let endpoint = tokio::task::spawn_blocking(move || read_api_endpoint_record(&app_dir))
            .await
            .map_err(|_| DmcError::internal("读取本机端点任务异常结束。"))??;
        let online = match endpoint {
            Some(endpoint) if endpoint.info.port != 0 && endpoint.owner_is_live()? => {
                let online = Online::new(endpoint)?;
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(cancelled()),
                    probe = online.probe_health(verify_root.then_some(paths.data_root.as_path())) => probe?,
                }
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
                session.endpoint.info.version.as_str()
            });
        let mut status = json!({"version": version, "mode": self.mode()});
        status["capabilities"] = caps;
        Ok(status)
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

    /// 在线接收指定频道的 SSE JSON 帧，通过回调处理。
    pub async fn events(
        &self,
        topics: Option<&str>,
        cancel: &CancellationToken,
        mut emit: impl FnMut(Value) -> DmcResult<()>,
    ) -> DmcResult<()> {
        self.read_events(topics, cancel, async |event| emit(event))
            .await
    }

    /// 在线接收指定频道的 SSE JSON 帧并异步推入有界通道，慢消费者阻塞时仍立即响应取消（P1-18）。
    pub async fn stream_events(
        &self,
        topics: Option<&str>,
        cancel: &CancellationToken,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> DmcResult<()> {
        self.read_events(topics, cancel, async |event| {
            let mut line = serde_json::to_vec(&event)?;
            line.push(b'\n');
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(cancelled()),
                sent = tx.send(line) => sent.map_err(|_| DmcError::internal("标准输出写入通道提前关闭。")),
            }
        }).await
    }

    async fn read_events(
        &self,
        topics: Option<&str>,
        cancel: &CancellationToken,
        mut emit: impl AsyncFnMut(Value) -> DmcResult<()>,
    ) -> DmcResult<()> {
        let online = self
            .online
            .as_ref()
            .ok_or_else(|| DmcError::gui_not_connected("请先打开桌面端以订阅事件。"))?;
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancelled()),
            res = online.open_sse(topics) => res,
        }?;
        let mut stream = response.bytes_stream();
        let mut frame = SseFrame::default();
        loop {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancelled()),
                chunk = stream.next() => chunk,
            };
            let Some(chunk) = next else { return Ok(()) };
            let chunk = chunk.map_err(|_| DmcError::network("桌面事件流连接中断。"))?;
            for segment in chunk.split_inclusive(|&byte| byte == b'\n') {
                if let Some(event) = frame.push(segment)? {
                    emit(event).await?;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;

fn cancelled() -> DmcError {
    DmcError::cancelled("已取消命令行等待。")
}
