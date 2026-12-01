//! Authenticated loopback transport for health probes, command calls and SSE subscriptions.

use std::{error::Error as StdError, io, time::Duration};

use dmc_core::{storage::ApiEndpoint, CallRequest, CallResponse, DmcError, DmcResult};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::Value;

const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct Online {
    http: Client,
    pub(super) endpoint: ApiEndpoint,
}

#[derive(Deserialize)]
struct Health {
    ok: bool,
    pid: u32,
    version: String,
}

fn is_connection_refused(err: &reqwest::Error) -> bool {
    if err.is_timeout() {
        return false;
    }
    let mut cur: Option<&(dyn StdError + 'static)> = Some(err);
    while let Some(source) = cur {
        if let Some(io_err) = source.downcast_ref::<io::Error>() {
            if matches!(
                io_err.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::AddrNotAvailable
            ) {
                return true;
            }
        }
        cur = source.source();
    }
    false
}

impl Online {
    pub(super) fn new(endpoint: ApiEndpoint) -> DmcResult<Self> {
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(HEALTH_TIMEOUT)
            .build()
            .map_err(|_| DmcError::internal("无法构造本机 HTTP 客户端。"))?;
        Ok(Self { http, endpoint })
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.endpoint.info.port)
    }

    fn verify_owner(&self) -> DmcResult<()> {
        if self.endpoint.owner_is_live()? {
            Ok(())
        } else {
            Err(DmcError::conflict(
                "The recorded desktop process has exited",
            ))
        }
    }

    pub(super) async fn probe_health(
        self,
        expected_root: Option<&std::path::Path>,
    ) -> DmcResult<Option<Self>> {
        let mut response = match self
            .http
            .get(self.url("/v1/health"))
            .timeout(HEALTH_TIMEOUT)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) if is_connection_refused(&err) => return Ok(None),
            Err(err) if err.is_timeout() => {
                return Err(DmcError::network("连接桌面端本机 API 健康检查超时。"))
            }
            Err(_) => return Err(DmcError::network("无法访问桌面端本机 API 健康检查端点。")),
        };
        // Both desktop implementations return the protocol's structured authentication
        // error on an anonymous probe. Reject unknown services before authentication.
        if response.status() != StatusCode::UNAUTHORIZED {
            return Err(DmcError::conflict(
                "Unexpected anonymous local API health response",
            ));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| DmcError::network("Invalid local API challenge"))?
        {
            if chunk.len() > 8192 - body.len() {
                return Err(DmcError::auth_failed("Oversized local API challenge"));
            }
            body.extend_from_slice(&chunk);
        }
        let unauthorized = serde_json::from_slice::<CallResponse>(&body).ok();
        if !unauthorized.is_some_and(|r| {
            !r.ok
                && r.error
                    .is_some_and(|e| e.code == dmc_core::ErrorCode::AuthFailed)
        }) {
            return Err(DmcError::auth_failed(
                "Unrecognized local API authentication challenge",
            ));
        }
        self.verify_owner()?;
        let response = self
            .http
            .get(self.url("/v1/health"))
            .bearer_auth(&self.endpoint.info.token)
            .timeout(HEALTH_TIMEOUT)
            .send()
            .await
            .map_err(|_| DmcError::network("Authenticated desktop health probe failed"))?;
        let status = response.status();
        if !status.is_success() {
            if let Ok(CallResponse {
                error: Some(err), ..
            }) = response.json().await
            {
                return Err(err);
            }
            return Err(match status {
                StatusCode::UNAUTHORIZED => {
                    DmcError::auth_failed("本机 API 口令缺失或与运行中的桌面端不匹配。")
                }
                StatusCode::FORBIDDEN => DmcError::approval_denied("本机 API 拒绝了健康检查请求。"),
                _ => DmcError::network(format!(
                    "本机 API 健康检查失败（HTTP {}）。",
                    status.as_u16()
                )),
            });
        }
        let health: Health = response
            .json()
            .await
            .map_err(|_| DmcError::network("本机 API 返回了无效的健康检查 JSON。"))?;
        if !health.ok {
            return Err(DmcError::network("桌面端本机 API 报告状态未就绪。"));
        }
        if health.pid != self.endpoint.info.pid || health.version != self.endpoint.info.version {
            return Err(DmcError::conflict(
                "本机 API 端点进程或版本与发现文件不一致，请重试或检查桌面端。",
            ));
        }
        if let Some(root) = expected_root {
            let status = tokio::time::timeout(
                HEALTH_TIMEOUT,
                self.call(CallRequest {
                    command: "app.status".into(),
                    params: serde_json::json!({}),
                    confirm_token: None,
                }),
            )
            .await
            .map_err(|_| DmcError::network("Desktop DataRoot handshake timed out"))??;
            Self::verify_root(root, &status)?;
        }
        Ok(Some(self))
    }

    pub(super) fn verify_root(root: &std::path::Path, status: &Value) -> DmcResult<()> {
        let expected = dmc_core::storage::data_root_identity(root).map_err(|_| {
            DmcError::conflict("Cannot match requested DataRoot to desktop DataRoot")
        })?;
        if status["data_root_id"] != serde_json::json!(expected) {
            return Err(DmcError::conflict(
                "The running desktop uses a different or unverified DataRoot",
            ));
        }
        Ok(())
    }

    pub(super) async fn call(&self, request: CallRequest) -> DmcResult<Value> {
        self.verify_owner()?;
        let response = self
            .http
            .post(self.url("/v1/call"))
            .bearer_auth(&self.endpoint.info.token)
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

    pub(super) async fn open_sse(&self, topics: Option<&str>) -> DmcResult<reqwest::Response> {
        self.verify_owner()?;
        let mut request = self
            .http
            .get(self.url("/v1/events"))
            .bearer_auth(&self.endpoint.info.token);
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
        Ok(response)
    }
}
