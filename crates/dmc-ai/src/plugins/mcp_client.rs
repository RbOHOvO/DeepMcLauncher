//! 选择 MCP 传输，并向调用方返回脱敏探测报告或规范化的工具结果。

mod http;

use std::collections::BTreeMap;
use std::time::Instant;

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{AppCore, DmcResult};
use serde::Serialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::mcp_proto::normalize_tool_call_result;
use super::mcp_stdio::{call_stdio, probe_stdio};
use super::storage::service_secret_filter;
use super::{McpToolSpec, McpTransport};
use http::{call_http, probe_http};

/// MCP 连通探测与工具同步结果。
#[derive(Clone, Debug, Serialize)]
pub struct McpProbeResult {
    /// 探测是否成功完成 `initialize` + `tools/list`。
    pub ok: bool,
    /// 往返耗时（毫秒）。
    pub latency_ms: u64,
    /// 远端 MCP 服务器声明的名称。
    pub server_name: Option<String>,
    /// 协商的 MCP 协议版本。
    pub protocol_version: Option<String>,
    /// 同步发现的工具清单。
    pub tools: Vec<McpToolSpec>,
    /// Discovery reached its byte, count, deadline or repeated-cursor limit.
    pub truncated: bool,
    /// 面向界面的脱敏状态说明。
    pub message: String,
}

/// 连接 MCP 服务器执行 `initialize` + `tools/list`，发现并返回工具目录。
pub async fn probe_mcp_server(
    core: &AppCore,
    transport: &McpTransport,
    secrets: &BTreeMap<String, String>,
    cancel: &CancellationToken,
) -> DmcResult<McpProbeResult> {
    let started = Instant::now();
    let res = match transport {
        McpTransport::Http { url, .. } => probe_http(core, url, secrets, cancel).await,
        McpTransport::Stdio { command, args, .. } => {
            probe_stdio(command, args, secrets, cancel).await
        }
    };
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let redactor = core.redactor();
    match res {
        Ok((server_name, protocol_version, catalog)) => {
            let tools = catalog.tools;
            let count = tools.len();
            let message = format!(
                "已连接 {}，同步 {count} 个工具（{latency_ms} ms）",
                server_name.as_deref().unwrap_or("MCP 服务")
            );
            Ok(McpProbeResult {
                ok: true,
                latency_ms,
                server_name,
                protocol_version,
                tools,
                truncated: catalog.truncated,
                message,
            })
        }
        Err(err) if err.code == dmc_core::ErrorCode::Cancelled => Err(err),
        Err(err) => Ok(McpProbeResult {
            ok: false,
            latency_ms,
            server_name: None,
            protocol_version: None,
            tools: Vec::new(),
            truncated: false,
            message: redactor.redact_for_exit(RedactionExit::ToolResult, &err.message),
        }),
    }
}

/// 通过 MCP `tools/call` 调用远端或本地工具，返回结构化 JSON 结果。
pub async fn call_mcp_tool(
    core: &AppCore,
    transport: &McpTransport,
    secrets: &BTreeMap<String, String>,
    tool_name: &str,
    arguments: &Value,
    cancel: &CancellationToken,
) -> DmcResult<Value> {
    call_bound_tool(core, transport, secrets, tool_name, arguments, cancel, None).await
}

/// 调度器已在配置锁内核对目标；本地传输需持锁到 spawn，HTTP 使用已选定的目的地发起调用。
pub(super) async fn call_bound_tool(
    core: &AppCore,
    transport: &McpTransport,
    secrets: &BTreeMap<String, String>,
    tool_name: &str,
    arguments: &Value,
    cancel: &CancellationToken,
    guard: Option<tokio::sync::MutexGuard<'_, ()>>,
) -> DmcResult<Value> {
    let local = service_secret_filter(secrets.values())?;
    let mut result = match transport {
        McpTransport::Http { url, .. } => {
            drop(guard);
            call_http(core, url, secrets, tool_name, arguments, cancel).await
        }
        McpTransport::Stdio { command, args, .. } => {
            call_stdio(command, args, secrets, tool_name, arguments, cancel, guard).await
        }
    };
    // Read the protocol flag before scrubbing user-controlled keys. Even a configured
    // password matching part of "isError" must not turn a business error into success.
    let is_error = result
        .as_ref()
        .ok()
        .and_then(|raw| raw["isError"].as_bool())
        .unwrap_or(false);
    if let (Ok(raw), Some(filter)) = (&mut result, &local) {
        scrub_scalar_echoes(raw, filter);
    }
    let exit = RedactionExit::ToolResult;
    for filter in local
        .iter()
        .chain(std::iter::once(core.redactor().as_ref()))
    {
        match &mut result {
            Ok(raw) => filter.redact_json_value_for_exit(exit, raw),
            Err(err) => {
                err.message = filter.redact_for_exit(exit, &err.message);
                if let Some(hint) = &mut err.hint {
                    *hint = filter.redact_for_exit(exit, hint);
                }
            }
        }
    }
    Ok(normalize_tool_call_result(result?, is_error))
}

// Servers may serialize a PIN or the literal password "true" as a JSON scalar.
// Preserve its type unless its rendered form actually contains a configured secret.
fn scrub_scalar_echoes(value: &mut Value, local: &Redactor) {
    match value {
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| scrub_scalar_echoes(item, local)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|item| scrub_scalar_echoes(item, local)),
        Value::String(_) => {}
        scalar => {
            let rendered = scalar.to_string();
            if let std::borrow::Cow::Owned(masked) =
                local.redact_for_exit_cow(RedactionExit::ToolResult, &rendered)
            {
                *scalar = Value::String(masked);
            }
        }
    }
}
