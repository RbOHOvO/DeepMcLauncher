//! 自动探测 OpenAI 兼容端点 `/models` 并解析可用模型清单（全程走 NetClient 与五出口脱敏）。

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use dmc_core::security::RedactionExit;
use dmc_core::{DmcError, DmcResult, RedactedSecret};
use serde::Serialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::AiProfileModelsParams;
use crate::http_read::{read_response_bounded, BoundedReadError};
use crate::profile_credentials::{load_key_async, models_url, models_v1_fallback_url};

const MODELS_TIMEOUT_SECS: u64 = 15;
const MAX_RETURNED_MODELS: usize = 300;
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct RemoteModelEntry {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
}

/// 仅凭 `base_url` 与可选 `api_key`（或已保存档案 `id`）拉取服务端可用模型列表。
pub(super) async fn profile_models(
    bridge: &DesktopBridge,
    p: AiProfileModelsParams,
    cancel: CancellationToken,
) -> DmcResult<Value> {
    let cfg = bridge.core.config_snapshot().await;
    let saved = match p.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => cfg.ai_profiles.into_iter().find(|item| item.id == id),
        None => None,
    };
    let base_url = p
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| saved.as_ref().map(|s| s.base_url.clone()))
        .ok_or_else(|| DmcError::invalid_params("缺少 base_url"))?;
    let secret = match p
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(RedactedSecret::new(raw)),
        None => match saved.as_ref().filter(|s| !s.cred_key.is_empty()) {
            Some(s) => load_key_async(&bridge.core, s, &base_url)
                .await
                .ok()
                .flatten(),
            None => None,
        },
    };
    if let Some(sec) = &secret {
        bridge
            .core
            .redactor()
            .register("api_key", sec.expose_secret());
    }

    let primary_url = models_url(&base_url)?;
    let client = bridge.core.net_client().build_http_client_with(
        Some(Duration::from_secs(MODELS_TIMEOUT_SECS)),
        reqwest::redirect::Policy::none(),
    )?;
    let started = Instant::now();
    let mut attempt = send_models_req(&client, primary_url, secret.as_ref(), &cancel).await?;
    if matches!(&attempt, Ok(resp) if resp.status().as_u16() == 404) {
        if let Some(fallback) = models_v1_fallback_url(&base_url) {
            attempt = send_models_req(&client, fallback, secret.as_ref(), &cancel).await?;
        }
    }
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let redactor = bridge.core.redactor();
    match attempt {
        Ok(resp) if resp.status().is_success() => {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(MODELS_TIMEOUT_SECS);
            let bytes = match read_response_bounded(resp, MAX_BODY_BYTES, deadline, &cancel).await {
                Ok(b) => b,
                Err(BoundedReadError::Cancelled) => {
                    return Err(DmcError::cancelled("已取消模型拉取"))
                }
                Err(BoundedReadError::TooLarge) => {
                    return Ok(json!({
                        "ok": false,
                        "latency_ms": latency_ms,
                        "models": [],
                        "message": "服务端返回的模型列表体积过大，请手动填写模型标识。",
                    }))
                }
                Err(BoundedReadError::Timeout) => {
                    return Ok(json!({
                        "ok": false,
                        "latency_ms": latency_ms,
                        "models": [],
                        "message": "读取模型列表响应超时（15 秒），请手动填写模型标识。",
                    }))
                }
                Err(BoundedReadError::Transport(_)) => {
                    return Err(DmcError::network("读取模型列表响应失败"))
                }
            };
            let payload: Value = match serde_json::from_slice(&bytes) {
                Ok(val) => val,
                Err(_) => {
                    return Ok(json!({
                        "ok": false,
                        "latency_ms": latency_ms,
                        "models": [],
                        "message": "接口未返回标准 JSON 模型列表，可手动填写模型标识。",
                    }));
                }
            };
            let models = extract_models(&payload, &base_url);
            let msg = if models.is_empty() {
                "连接成功，但接口未返回可用模型列表".to_owned()
            } else {
                format!("已获取 {} 个可用模型", models.len())
            };
            Ok(json!({
                "ok": true,
                "latency_ms": latency_ms,
                "models": models,
                "message": msg,
            }))
        }
        Ok(resp) => Ok(json!({
            "ok": false,
            "latency_ms": latency_ms,
            "models": [],
            "message": format!("拉取模型列表失败（HTTP {}）", resp.status().as_u16()),
        })),
        Err(err) => Ok(json!({
            "ok": false,
            "latency_ms": latency_ms,
            "models": [],
            "message": redactor.redact_for_exit(
                RedactionExit::ToolResult,
                &format!("无法获取可用模型：{err}"),
            ),
        })),
    }
}

async fn send_models_req(
    client: &reqwest::Client,
    url: url::Url,
    secret: Option<&RedactedSecret>,
    cancel: &CancellationToken,
) -> DmcResult<Result<reqwest::Response, String>> {
    let mut req = client.get(url);
    if let Some(sec) = secret {
        req = req.bearer_auth(sec.expose_secret());
    }
    let res = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(DmcError::cancelled("已取消模型拉取")),
        r = tokio::time::timeout(Duration::from_secs(MODELS_TIMEOUT_SECS), req.send()) => r,
    };
    match res {
        Ok(Ok(resp)) => Ok(Ok(resp)),
        Ok(Err(err)) => Ok(Err(err.to_string())),
        Err(_) => Ok(Err("请求超时（15 秒）".to_owned())),
    }
}

/// 解析标准 OpenAI `{ data: [...] }` 及 Ollama `{ models: [...] }` 响应，去重排序并置顶默认推荐模型。
pub(crate) fn extract_models(payload: &Value, base_url: &str) -> Vec<RemoteModelEntry> {
    let list = payload
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| payload.get("models").and_then(Value::as_array))
        .or_else(|| payload.as_array());
    let Some(items) = list else {
        return Vec::new();
    };
    let mut by_id: BTreeMap<String, RemoteModelEntry> = BTreeMap::new();
    for item in items {
        let raw_id = item
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| item.get("name").and_then(Value::as_str))
            .or_else(|| item.get("model").and_then(Value::as_str))
            .or_else(|| item.as_str());
        let Some(id) = raw_id.map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let owned_by = item
            .get("owned_by")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let context_window = ["context_length", "context_window", "max_context_length"]
            .iter()
            .find_map(|k| item.get(*k).and_then(Value::as_u64))
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n >= 1024)
            .or_else(|| infer_known_context_window(id));
        by_id.entry(id.to_owned()).or_insert(RemoteModelEntry {
            id: id.to_owned(),
            owned_by,
            context_window,
        });
    }
    let mut out: Vec<RemoteModelEntry> = by_id.into_values().take(MAX_RETURNED_MODELS).collect();
    if base_url.to_ascii_lowercase().contains("deepseek") {
        out.sort_by_key(|m| match m.id.as_str() {
            "deepseek-flash" => (0u8, m.id.clone()),
            "deepseek-v4-pro" => (1u8, m.id.clone()),
            s if s.starts_with("deepseek-v4") => (2u8, m.id.clone()),
            "deepseek-reasoner" => (3u8, m.id.clone()),
            "deepseek-chat" => (4u8, m.id.clone()),
            _ => (5u8, m.id.clone()),
        });
    }
    out
}

fn infer_known_context_window(model_id: &str) -> Option<u32> {
    let low = model_id.to_ascii_lowercase();
    let bare = low.rsplit('/').next().unwrap_or(&low);
    if bare == "deepseek-flash" || bare.starts_with("deepseek-v4") {
        Some(1_048_576)
    } else if bare == "deepseek-reasoner"
        || bare == "deepseek-chat"
        || bare.starts_with("deepseek-v3")
        || bare.contains("deepseek-r1")
    {
        Some(131_072)
    } else {
        None
    }
}

#[cfg(test)]
#[path = "models_fetch_tests.rs"]
mod tests;
