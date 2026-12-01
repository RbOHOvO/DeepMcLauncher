//! 执行 MCP HTTP 握手和 RPC，限制重定向、响应大小及每次调用的截止时间。

use std::collections::BTreeMap;
use std::time::Duration;

use dmc_core::{AppCore, DmcError, DmcResult};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE};
use serde_json::Value;
use tokio::time::Instant as TokioInstant;
use tokio_util::sync::CancellationToken;

use crate::http_read::{read_response_bounded, read_response_preview, BoundedReadError};
use crate::plugins::mcp_proto::{
    extract_rpc_result, init_payload, initialized_notification, parse_sse_rpc_response,
    tools_call_payload, McpSseScanner, MCP_TIMEOUT_SECS,
};
use crate::plugins::{
    discovery::{self, Probe, WireBudget},
    mcp_http_canonical_origin,
};

fn build_http_headers(secrets: &BTreeMap<String, String>) -> DmcResult<HeaderMap> {
    let mut map = HeaderMap::new();
    map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    map.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/event-stream"),
    );
    for (k, v) in secrets {
        let name = HeaderName::from_bytes(k.trim().as_bytes())
            .map_err(|_| DmcError::invalid_params(format!("无效的 HTTP 请求头名称：{k}")))?;
        let val = HeaderValue::from_str(v.trim())
            .map_err(|_| DmcError::invalid_params(format!("HTTP 请求头「{k}」包含非法字符。")))?;
        map.insert(name, val);
    }
    Ok(map)
}

fn build_redirect_policy(initial_origin: String, has_secrets: bool) -> reqwest::redirect::Policy {
    if has_secrets {
        // 携带自定义请求头密钥时彻底禁止自动重定向，杜绝跨源或降级转发敏感头（P0-9）。
        return reqwest::redirect::Policy::none();
    }
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 3 {
            return attempt.error("MCP HTTP 重定向次数超限");
        }
        let next = attempt.url();
        let prev_https = attempt
            .previous()
            .last()
            .is_some_and(|u| u.scheme() == "https");
        if prev_https && next.scheme() != "https" {
            return attempt.error("禁止 HTTPS 降级重定向至 HTTP");
        }
        match mcp_http_canonical_origin(next.as_str()) {
            Ok(origin) if origin == initial_origin => attempt.follow(),
            _ => attempt.error("拒绝跨源 MCP HTTP 重定向"),
        }
    })
}

struct HttpSession<'a> {
    client: reqwest::Client,
    url: &'a str,
    headers: HeaderMap,
    sid: Option<String>,
    deadline: TokioInstant,
    cancel: &'a CancellationToken,
}

impl HttpSession<'_> {
    async fn send(
        &self,
        body: &Value,
        expected_id: Option<u64>,
        budget: &mut WireBudget,
    ) -> DmcResult<(Option<String>, Option<Value>)> {
        let cancel = self.cancel;
        let deadline = self.deadline;
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("已取消 MCP 请求。"));
        }
        if TokioInstant::now() >= deadline {
            return Err(DmcError::internal("MCP HTTP 请求超时。"));
        }
        let mut req = self
            .client
            .post(self.url)
            .headers(self.headers.clone())
            .json(body);
        if let Some(sid) = self
            .sid
            .as_deref()
            .and_then(|s| HeaderValue::from_str(s).ok())
        {
            req = req.header("mcp-session-id", sid);
        }
        let resp = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(DmcError::cancelled("已取消 MCP 请求。")),
            out = tokio::time::timeout_at(deadline, req.send()) => {
                out.map_err(|_| DmcError::internal("MCP HTTP 请求超时。"))?
                   .map_err(|err| DmcError::internal(format!("无法连接 MCP HTTP 服务：{err}")))?
            }
        };
        accept_response(resp, expected_id, deadline, cancel, budget).await
    }
}

async fn accept_response(
    resp: reqwest::Response,
    expected_id: Option<u64>,
    deadline: TokioInstant,
    cancel: &CancellationToken,
    budget: &mut WireBudget,
) -> DmcResult<(Option<String>, Option<Value>)> {
    let next_sid = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let status = resp.status();
    if !status.is_success() {
        let preview = read_response_preview(resp, 1024, deadline, cancel)
            .await
            .bytes;
        return Err(DmcError::internal(format!(
            "MCP 服务返回 HTTP {}：{}",
            status.as_u16(),
            String::from_utf8_lossy(&preview).trim()
        )));
    }
    let Some(req_id) = expected_id else {
        read_body(resp, deadline, cancel, budget).await?;
        return Ok((next_sid, None));
    };
    let frame = read_rpc_frame(resp, req_id, deadline, cancel, budget).await?;
    Ok((next_sid, Some(extract_rpc_result(frame, req_id)?)))
}

async fn read_rpc_frame(
    mut resp: reqwest::Response,
    req_id: u64,
    deadline: TokioInstant,
    cancel: &CancellationToken,
    budget: &mut WireBudget,
) -> DmcResult<Value> {
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.contains("text/event-stream") {
        return read_sse_rpc_incremental(&mut resp, req_id, deadline, cancel, budget).await;
    }
    let raw = read_body(resp, deadline, cancel, budget).await?;
    let trimmed = raw
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(&raw)
        .trim_ascii_start();
    if trimmed.starts_with(b"event:") || trimmed.starts_with(b"data:") {
        parse_sse_rpc_response(&raw, req_id)
    } else {
        serde_json::from_slice::<Value>(&raw)
            .map_err(|err| DmcError::internal(format!("MCP 响应 JSON 格式无效：{err}")))
    }
}

async fn read_body(
    resp: reqwest::Response,
    deadline: TokioInstant,
    cancel: &CancellationToken,
    budget: &mut WireBudget,
) -> DmcResult<Vec<u8>> {
    match read_response_bounded(resp, budget.remaining, deadline, cancel).await {
        Ok(bytes) => {
            budget.charge(bytes.len())?;
            Ok(bytes)
        }
        Err(BoundedReadError::Cancelled) => Err(DmcError::cancelled("已取消 MCP 请求。")),
        Err(BoundedReadError::Timeout) => Err(DmcError::internal("MCP HTTP 响应超时。")),
        Err(BoundedReadError::TooLarge) => {
            budget.exceeded = true;
            Err(DmcError::internal("MCP 响应体超过 2 MiB 安全上限。"))
        }
        Err(BoundedReadError::Transport(err)) => {
            Err(DmcError::internal(format!("读取 MCP 响应流失败：{err}")))
        }
    }
}

async fn read_sse_rpc_incremental(
    resp: &mut reqwest::Response,
    expected_id: u64,
    deadline: TokioInstant,
    cancel: &CancellationToken,
    budget: &mut WireBudget,
) -> DmcResult<Value> {
    let mut scanner = McpSseScanner::new(expected_id);
    loop {
        let next = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(DmcError::cancelled("已取消 MCP 请求。")),
            res = tokio::time::timeout_at(deadline, resp.chunk()) => {
                res.map_err(|_| DmcError::internal("MCP SSE 响应超时。"))?
                   .map_err(|err| DmcError::internal(format!("读取 MCP SSE 响应流失败：{err}")))?
            }
        };
        let Some(chunk) = next else {
            return scanner.finish();
        };
        budget.charge(chunk.len())?;
        if let Some(frame) = scanner.push_chunk(&chunk)? {
            return Ok(frame);
        }
    }
}

async fn initialize<'a>(
    core: &AppCore,
    url: &'a str,
    secrets: &BTreeMap<String, String>,
    cancel: &'a CancellationToken,
) -> DmcResult<(HttpSession<'a>, Value)> {
    let deadline = TokioInstant::now() + Duration::from_secs(MCP_TIMEOUT_SECS);
    let url = url.trim();
    let origin = mcp_http_canonical_origin(url)?;
    let headers = build_http_headers(secrets)?;
    let client = core.net_client().build_http_client_with(
        Some(Duration::from_secs(MCP_TIMEOUT_SECS)),
        build_redirect_policy(origin, !secrets.is_empty()),
    )?;
    let mut session = HttpSession {
        client,
        url,
        headers,
        sid: None,
        deadline,
        cancel,
    };
    let (sid, init_val) = session
        .send(&init_payload(1), Some(1), &mut WireBudget::default())
        .await?;
    session.sid = sid;
    session
        .send(
            &initialized_notification(),
            None,
            &mut WireBudget::default(),
        )
        .await?;
    Ok((session, init_val.unwrap_or_default()))
}

#[async_trait::async_trait]
impl discovery::ListTransport for HttpSession<'_> {
    fn deadline(&self) -> TokioInstant {
        self.deadline
    }
    async fn page(&mut self, request: Value, id: u64, budget: &mut WireBudget) -> DmcResult<Value> {
        Ok(self
            .send(&request, Some(id), budget)
            .await?
            .1
            .unwrap_or_default())
    }
}

pub(super) async fn probe_http(
    core: &AppCore,
    url: &str,
    secrets: &BTreeMap<String, String>,
    cancel: &CancellationToken,
) -> DmcResult<Probe> {
    let (mut session, init) = initialize(core, url, secrets, cancel).await?;
    let catalog = discovery::collect(&mut session).await?;
    Ok(discovery::report(init, catalog))
}

pub(super) async fn call_http(
    core: &AppCore,
    url: &str,
    secrets: &BTreeMap<String, String>,
    tool_name: &str,
    arguments: &Value,
    cancel: &CancellationToken,
) -> DmcResult<Value> {
    let (session, _) = initialize(core, url, secrets, cancel).await?;
    Ok(session
        .send(
            &tools_call_payload(2, tool_name, arguments),
            Some(2),
            &mut WireBudget::default(),
        )
        .await?
        .1
        .unwrap_or_default())
}

#[cfg(test)]
mod tests;
