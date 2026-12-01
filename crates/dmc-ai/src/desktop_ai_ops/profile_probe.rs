//! 用脱敏的最小请求探测模型接口；临时密钥只绑定本次请求的来源。

use std::time::{Duration, Instant};

use dmc_core::security::RedactionExit;
use dmc_core::{DmcError, DmcResult, RedactedSecret};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::{AiProfileTestOutcome, AiProfileTestParams};
use crate::profile_credentials::{completion_url, load_key_async};

const PROBE_TIMEOUT_SECS: u64 = 15;

pub(super) async fn profile_test(
    bridge: &DesktopBridge,
    p: AiProfileTestParams,
    cancel: CancellationToken,
) -> DmcResult<Value> {
    let cfg = bridge.core.config_snapshot().await;
    let saved = match p.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => Some(
            cfg.ai_profiles
                .into_iter()
                .find(|item| item.id == id)
                .ok_or_else(|| DmcError::not_found("未找到指定的模型配置"))?,
        ),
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
    let model_id = p
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| saved.as_ref().map(|s| s.model_id.clone()))
        .ok_or_else(|| DmcError::invalid_params("缺少 model_id"))?;
    let secret = match p
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(RedactedSecret::new(raw)),
        None => match saved.as_ref().filter(|s| !s.cred_key.is_empty()) {
            Some(s) => load_key_async(&bridge.core, s, &base_url).await?,
            None => None,
        },
    };
    if let Some(sec) = &secret {
        bridge
            .core
            .redactor()
            .register("api_key", sec.expose_secret());
    }
    let url = completion_url(&base_url)?;
    let client = bridge.core.net_client().build_http_client_with(
        Some(Duration::from_secs(PROBE_TIMEOUT_SECS)),
        reqwest::redirect::Policy::none(),
    )?;
    let probe_body = crate::prompt::build_profile_test_body(&base_url, &model_id);
    let mut req = client.post(url).json(&probe_body);
    if let Some(sec) = &secret {
        req = req.bearer_auth(sec.expose_secret());
    }
    let started = Instant::now();
    let send_res = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(DmcError::cancelled("已取消连通性测试")),
        res = tokio::time::timeout(Duration::from_secs(PROBE_TIMEOUT_SECS), req.send()) => res,
    };
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let redactor = bridge.core.redactor();
    let outcome = match send_res {
        Ok(Ok(resp)) if resp.status().is_success() => AiProfileTestOutcome {
            ok: true,
            latency_ms,
            model_id,
            message: format!("连接成功（HTTP {}）", resp.status().as_u16()),
        },
        Ok(Ok(resp)) => {
            let status = resp.status().as_u16();
            let hint = match status {
                401 => "API Key 无效",
                402 => "账户余额不足",
                404 => "接口地址或模型不存在",
                429 => "触发限流",
                _ => "",
            };
            let preview = crate::http_read::read_response_preview(
                resp,
                2048,
                tokio::time::Instant::now() + Duration::from_secs(5),
                &cancel,
            )
            .await
            .bytes;
            let detail = (!preview.is_empty())
                .then(|| serde_json::from_slice::<Value>(&preview).ok())
                .flatten()
                .and_then(|v| {
                    v.pointer("/error/message")
                        .and_then(Value::as_str)
                        .or_else(|| v.get("message").and_then(Value::as_str))
                        .map(|s| redactor.redact_for_exit(RedactionExit::ToolResult, s.trim()))
                })
                .filter(|s| !s.is_empty());
            let mut message = format!("模型服务端返回 HTTP {status}");
            if !hint.is_empty() {
                message.push_str(&format!("（{hint}）"));
            }
            if let Some(detail) = detail {
                let short: String = detail.chars().take(160).collect();
                message.push_str(&format!("：{short}"));
            }
            AiProfileTestOutcome {
                ok: false,
                latency_ms,
                model_id,
                message,
            }
        }
        Ok(Err(err)) => AiProfileTestOutcome {
            ok: false,
            latency_ms,
            model_id,
            message: redactor.redact_for_exit(
                RedactionExit::ToolResult,
                &format!("无法连接模型服务：{err}"),
            ),
        },
        Err(_) => AiProfileTestOutcome {
            ok: false,
            latency_ms,
            model_id,
            message: "模型连接超时（15 秒）".to_owned(),
        },
    };
    Ok(serde_json::to_value(outcome)?)
}
