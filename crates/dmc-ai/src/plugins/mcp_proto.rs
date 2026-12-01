//! MCP JSON-RPC 2.0 协议帧构造、流式 SSE 增量抽取与 `tools/list` / `tools/call` 结果规整。

use dmc_core::{DmcError, DmcResult};
use serde_json::{json, Value};

use super::McpToolSpec;
use crate::tools::canonical_json;

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
pub(super) const MCP_TIMEOUT_SECS: u64 = 25;
pub(super) const MAX_MCP_BODY_BYTES: usize = 2 * 1024 * 1024;

pub(super) fn init_payload(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "DeepMinecraft", "version": "1.0.0" }
        }
    })
}

pub(super) fn initialized_notification() -> Value {
    json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
}

pub(super) fn tools_list_payload(id: u64) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list", "params": {} })
}

pub(super) fn tools_call_payload(id: u64, name: &str, arguments: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments }
    })
}

pub(super) fn is_matching_rpc_response(frame: &Value, expected_id: u64) -> bool {
    frame.get("id").and_then(Value::as_u64) == Some(expected_id)
        && frame.get("method").is_none()
        && (frame.get("result").is_some() || frame.get("error").is_some())
}

pub(super) fn extract_rpc_result(mut frame: Value, expected_id: u64) -> DmcResult<Value> {
    if !is_matching_rpc_response(&frame, expected_id) {
        return Err(DmcError::internal(format!(
            "MCP JSON-RPC 响应 ID 不匹配（期望 {expected_id}）。"
        )));
    }
    if let Some(err) = frame.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("未知 MCP 错误");
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
        return Err(DmcError::internal(format!("MCP 错误（{code}）：{msg}")));
    }
    // The frame matcher requires result or error; the error branch above has returned.
    Ok(frame["result"].take())
}

/// 按块增量扫描 MCP HTTP SSE 流，在命中 `expected_id` 帧时立即返回且绝不回退异号响应。
pub(super) struct McpSseScanner {
    expected_id: u64,
    consumed: usize,
    lines: crate::sse_lines::SseLines,
    data_buf: String,
}

impl McpSseScanner {
    pub(super) fn new(expected_id: u64) -> Self {
        Self {
            expected_id,
            consumed: 0,
            lines: Default::default(),
            data_buf: String::new(),
        }
    }

    pub(super) fn push_chunk(&mut self, chunk: &[u8]) -> DmcResult<Option<Value>> {
        self.consumed = self.consumed.saturating_add(chunk.len());
        if self.consumed > MAX_MCP_BODY_BYTES {
            return Err(DmcError::internal("MCP SSE 响应流超过 2 MiB 安全上限。"));
        }
        let mut remaining = chunk;
        while let Some(line) = self.lines.next(&mut remaining, MAX_MCP_BODY_BYTES)? {
            if let Some(found) = self.accept_line(&line)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    pub(super) fn finish(mut self) -> DmcResult<Value> {
        let line = std::mem::take(&mut self.lines).tail();
        if !line.is_empty() {
            if let Some(found) = self.accept_line(&line)? {
                return Ok(found);
            }
        }
        if let Some(found) = self.flush_event()? {
            return Ok(found);
        }
        Err(DmcError::internal(
            "MCP SSE 流中未找到匹配请求 ID 的 JSON-RPC 响应。",
        ))
    }

    fn accept_line(&mut self, raw_line: &[u8]) -> DmcResult<Option<Value>> {
        let trimmed = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if trimmed.is_empty() {
            return self.flush_event();
        }
        if let Some(rest) = trimmed.strip_prefix(b"data:") {
            let rest = rest.strip_prefix(b" ").unwrap_or(rest);
            let piece = std::str::from_utf8(rest)
                .map_err(|_| DmcError::internal("MCP SSE 数据不是合法 UTF-8。"))?;
            let add_len = piece.len() + usize::from(!self.data_buf.is_empty());
            if self.data_buf.len().saturating_add(add_len) > MAX_MCP_BODY_BYTES {
                return Err(DmcError::internal("MCP SSE 单帧超过 2 MiB 安全上限。"));
            }
            if !self.data_buf.is_empty() {
                self.data_buf.push('\n');
            }
            self.data_buf.push_str(piece);
        }
        Ok(None)
    }

    fn flush_event(&mut self) -> DmcResult<Option<Value>> {
        if self.data_buf.is_empty() {
            return Ok(None);
        }
        let parsed = serde_json::from_str::<Value>(&self.data_buf);
        self.data_buf.clear();
        if let Ok(val) = parsed {
            if is_matching_rpc_response(&val, self.expected_id) {
                return Ok(Some(val));
            }
        }
        Ok(None)
    }
}

pub(super) fn parse_sse_rpc_response(raw: &[u8], expected_id: u64) -> DmcResult<Value> {
    let mut scanner = McpSseScanner::new(expected_id);
    if let Some(found) = scanner.push_chunk(raw)? {
        return Ok(found);
    }
    scanner.finish()
}

pub(super) fn parse_tools_list(result: &Value, limit: usize) -> Vec<McpToolSpec> {
    let mut out = Vec::new();
    let Some(items) = result.get("tools").and_then(Value::as_array) else {
        return out;
    };
    for item in items.iter().take(limit) {
        let Some(name) = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let input_schema = item
            .get("inputSchema")
            .filter(|v| v.is_object())
            .cloned()
            .map(canonical_json)
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
        let destructive = item
            .pointer("/annotations/destructiveHint")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let read_only = item
            .pointer("/annotations/readOnlyHint")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && !destructive;
        out.push(McpToolSpec {
            name: name.to_owned(),
            description,
            input_schema,
            read_only,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub(super) fn normalize_tool_call_result(result: Value, is_error: bool) -> Value {
    let mut out = json!({ "ok": !is_error });
    if let Some(structured) = result.get("structuredContent") {
        out["content"] = structured.clone();
    }
    if let Some(blocks) = result.get("content").and_then(Value::as_array) {
        let texts: Vec<_> = blocks
            .iter()
            .filter_map(|block| {
                if let Some(text) = block["text"].as_str() {
                    return Some(text.to_owned());
                }
                let resource = block.get("resource")?;
                let uri = resource["uri"].as_str()?;
                Some(format!(
                    "[resource:{uri}]\n{}",
                    resource["text"].as_str().unwrap_or("")
                ))
            })
            .collect();
        if !texts.is_empty() {
            out["text"] = json!(texts.join("\n"));
        }
        if result.get("structuredContent").is_some() {
            out["content_blocks"] = json!(blocks);
        } else {
            out["content"] = json!(blocks);
        }
    } else if result.get("structuredContent").is_none() {
        out["raw"] = result;
    }
    if is_error {
        let detail = out
            .get("text")
            .and_then(Value::as_str)
            .map(|s| s.chars().take(240).collect::<String>())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "MCP 工具返回业务错误（isError=true）".to_owned());
        out["error"] = json!({
            "code": "MCP_TOOL_ERROR",
            "message": detail,
        });
    }
    out
}
