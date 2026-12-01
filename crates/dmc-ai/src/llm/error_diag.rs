//! 模型 HTTP 瞬态退避重试与脱敏错误诊断解析。

use std::time::Duration;

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::DmcError;
use reqwest::Response;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

const MAX_ERROR_BODY_BYTES: usize = 4 * 1024;
const ERROR_BODY_TIMEOUT_SECS: u64 = 5;
const MAX_RETRY_AFTER_SECS: u64 = 10;

/// 最大请求尝试次数（首次 + 最多 2 次瞬态退避重试）。
pub(super) const MAX_REQUEST_ATTEMPTS: usize = 3;

/// 判断 HTTP 状态码是否属于可安全重试的瞬态服务端/限流故障。
pub(super) fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

/// 计算下一次重试等待时长，优先尊重服务端 `Retry-After`（上限 10 秒）。
pub(super) fn retry_delay(attempt: usize, retry_after_header: Option<&str>) -> Duration {
    if let Some(secs) = retry_after_header
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&s| s > 0)
    {
        return Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS));
    }
    match attempt {
        0 => Duration::from_millis(400),
        _ => Duration::from_millis(1_200),
    }
}

/// 读取有界错误正文并经工具出口脱敏，保留 `HTTP <code>` 与清晰中文诊断提示（带 5 秒超时与取消响应）。
pub(super) async fn format_http_error(
    resp: Response,
    redactor: &Redactor,
    cancel: &CancellationToken,
) -> DmcError {
    if cancel.is_cancelled() {
        return DmcError::cancelled("已取消模型生成");
    }
    let code = resp.status().as_u16();
    let label = match code {
        400 => "请求参数不被接受",
        401 => "API Key 无效或无权限",
        402 => "账户余额不足",
        403 => "接口拒绝访问",
        404 => "接口地址或模型标识不存在",
        429 => "触发限流，请稍后重试",
        500 | 502 | 503 | 504 | 529 => "模型服务暂时过载",
        _ => "",
    };
    let detail = extract_error_detail(resp, redactor, cancel).await;
    if cancel.is_cancelled() {
        return DmcError::cancelled("已取消模型生成");
    }
    let mut msg = format!("模型接口返回 HTTP {code}");
    if !label.is_empty() {
        msg.push_str(&format!("（{label}）"));
    }
    let vision_unsupported = code == 400
        && detail.as_deref().is_some_and(|d| {
            let low = d.to_ascii_lowercase();
            low.contains("image_url")
                || low.contains("multimodal")
                || low.contains("vision")
                || low.contains("does not support image")
                || low.contains("expected a string")
        });
    if let Some(detail) = detail {
        msg.push_str(&format!("：{detail}"));
    }
    let err = DmcError::network(msg);
    if vision_unsupported {
        err.with_hint(
            "当前模型可能不支持图片输入，请切换到支持视觉的模型（如 GPT-4o / Gemini / Claude / Qwen-VL）后重试。",
        )
    } else {
        err
    }
}

async fn extract_error_detail(
    resp: Response,
    redactor: &Redactor,
    cancel: &CancellationToken,
) -> Option<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(ERROR_BODY_TIMEOUT_SECS);
    let buf = crate::http_read::read_response_preview(resp, MAX_ERROR_BODY_BYTES, deadline, cancel)
        .await
        .bytes;
    if buf.is_empty() || cancel.is_cancelled() {
        return None;
    }
    let raw = if let Ok(val) = serde_json::from_slice::<Value>(&buf) {
        val.pointer("/error/message")
            .and_then(Value::as_str)
            .or_else(|| val.get("message").and_then(Value::as_str))
            .or_else(|| val.get("detail").and_then(Value::as_str))
            .map(str::to_owned)
    } else {
        String::from_utf8(buf).ok()
    }?;
    let clean = redactor.redact_for_exit(RedactionExit::ToolResult, raw.trim());
    let single_line: String = clean
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(220)
        .collect();
    (!single_line.is_empty()).then_some(single_line)
}

/// 构造包含脱敏网络原因的传输错误，避免隐藏超时、断连或 TLS 根因。
pub(super) fn format_transport_error(
    prefix: &str,
    err: reqwest::Error,
    redactor: &Redactor,
) -> DmcError {
    let kind = if err.is_timeout() {
        "请求或读取超时"
    } else if err.is_connect() {
        "网络连接失败"
    } else if err.is_body() || err.is_decode() {
        "响应流读取中断"
    } else {
        ""
    };
    let raw = err.without_url().to_string();
    let clean = redactor.redact_for_exit(RedactionExit::ToolResult, raw.trim());
    let detail: String = clean
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(180)
        .collect();
    let mut msg = prefix.to_owned();
    if !kind.is_empty() {
        msg.push_str(&format!("（{kind}）"));
    }
    if !detail.is_empty() {
        msg.push_str(&format!("：{detail}"));
    }
    DmcError::network(msg)
}

/// 判断流式连接在尚未吐出任何内容前是否属于可安全重试一次的瞬态断流。
pub(super) fn is_retryable_pre_output_stream_error(err: &DmcError) -> bool {
    err.message.starts_with("模型流式连接中断") || err.message.starts_with("模型流式响应提前断开")
}
