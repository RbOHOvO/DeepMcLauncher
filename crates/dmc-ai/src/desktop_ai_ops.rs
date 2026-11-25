//! 桌面端 `ai.*` 指令路由与模型档案 CRUD / 连通探针实现。

mod sessions;

use std::time::{Duration, Instant};

use dmc_core::security::RedactionExit;
use dmc_core::storage::validate_id;
use dmc_core::{AiProfileMeta, DmcError, DmcResult, RedactedSecret};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::*;

const PROBE_TIMEOUT_SECS: u64 = 15;

pub(crate) async fn dispatch_ai_command(
    bridge: &DesktopBridge,
    command: &str,
    params: Value,
    cancel: CancellationToken,
) -> DmcResult<Value> {
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("命令已取消。"));
    }
    match command {
        "ai.profile_list" => {
            let _: EmptyAiParams = decode(params)?;
            profile_list(bridge).await
        }
        "ai.profile_upsert" => profile_upsert(bridge, decode(params)?).await,
        "ai.profile_delete" => profile_delete(bridge, decode(params)?).await,
        "ai.profile_test" => profile_test(bridge, decode(params)?, cancel).await,
        "ai.session_list" => sessions::session_list(bridge, decode(params)?).await,
        "ai.session_open" => sessions::session_open(bridge, decode(params)?).await,
        "ai.session_fork" => sessions::session_fork(bridge, decode(params)?).await,
        "ai.send_message" => sessions::send_message(bridge, decode(params)?, cancel).await,
        "ai.cancel" => sessions::cancel_session(bridge, decode(params)?).await,
        "ai.undo_turn" => sessions::undo_turn(bridge, decode(params)?).await,
        "ai.evaluate_clone_diff_card" => sessions::evaluate_diff(bridge, decode(params)?).await,
        _ => Err(DmcError::not_found(format!("未知 AI 桌面命令 {command}。"))),
    }
}

fn decode<T: DeserializeOwned>(params: Value) -> DmcResult<T> {
    serde_json::from_value(params)
        .map_err(|err| DmcError::invalid_params(format!("参数格式错误：{err}")))
}

fn build_completion_url(base: &str) -> DmcResult<Url> {
    let invalid = || {
        DmcError::invalid_params("模型基础网址必须为不含内嵌凭据、查询参数或片段的 HTTP(S) 地址")
    };
    let mut url = Url::parse(base.trim()).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    let path = url.path().trim_end_matches('/');
    let next = if path.ends_with("/chat/completions") {
        path.to_owned()
    } else {
        format!("{path}/chat/completions")
    };
    url.set_path(&next);
    Ok(url)
}

fn to_safe_view(bridge: &DesktopBridge, meta: &AiProfileMeta) -> AiProfileSafeView {
    let has_api_key = !meta.cred_key.trim().is_empty()
        && bridge
            .core
            .vault()
            .ok()
            .and_then(|v| v.get(&meta.cred_key).ok().flatten())
            .is_some_and(|s| !s.expose_secret().is_empty());
    AiProfileSafeView {
        id: meta.id.clone(),
        name: meta.name.clone(),
        base_url: meta.base_url.clone(),
        model_id: meta.model_id.clone(),
        role: meta.role.clone(),
        context_window: meta.context_window,
        reasoning_replay_policy: meta.reasoning_replay_policy,
        is_active: meta.is_active,
        has_api_key,
    }
}

async fn profile_list(bridge: &DesktopBridge) -> DmcResult<Value> {
    let cfg = bridge.core.config_snapshot().await;
    let profiles: Vec<_> = cfg
        .ai_profiles
        .iter()
        .map(|p| to_safe_view(bridge, p))
        .collect();
    Ok(json!({ "ai_enabled": cfg.ai_enabled, "profiles": profiles }))
}

async fn profile_upsert(bridge: &DesktopBridge, p: AiProfileUpsertParams) -> DmcResult<Value> {
    validate_id(&p.id)?;
    let name = p.name.trim();
    let model_id = p.model_id.trim();
    let role = p.role.trim();
    if name.is_empty() || model_id.is_empty() || role.is_empty() || p.context_window < 1024 {
        return Err(DmcError::invalid_params(
            "模型名称、模型 ID、角色不能为空，且上下文窗口至少为 1024。",
        ));
    }
    let _ = build_completion_url(&p.base_url)?;
    let _guard = bridge.profile_lock.lock().await;
    let vault = bridge.core.vault()?;
    let canonical_cred_key = format!("ai_profile:{}", p.id);
    // 先将新密钥写入加密凭据箱并注册进脱敏自动机，再落盘 config.toml 防悬空引用。
    if let Some(raw) = p
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        vault.set(&canonical_cred_key, RedactedSecret::new(raw))?;
        bridge.core.redactor().register("api_key", raw);
    }
    let mut cfg = bridge.core.config_snapshot().await;
    let prev_cred = cfg
        .ai_profiles
        .iter()
        .find(|item| item.id == p.id)
        .map(|item| item.cred_key.clone())
        .unwrap_or_default();
    let cred_key = if vault.get(&canonical_cred_key)?.is_some() {
        canonical_cred_key
    } else if !prev_cred.is_empty() && vault.get(&prev_cred)?.is_some() {
        prev_cred
    } else {
        String::new()
    };
    let record = AiProfileMeta {
        id: p.id.clone(),
        name: name.to_owned(),
        base_url: p.base_url.trim().to_owned(),
        model_id: model_id.to_owned(),
        cred_key,
        role: role.to_owned(),
        context_window: p.context_window,
        reasoning_replay_policy: p.reasoning_replay_policy,
        is_active: p.is_active,
    };
    if record.is_active {
        for item in &mut cfg.ai_profiles {
            if item.role == record.role && item.id != record.id {
                item.is_active = false;
            }
        }
    }
    if let Some(slot) = cfg.ai_profiles.iter_mut().find(|item| item.id == record.id) {
        *slot = record.clone();
    } else {
        cfg.ai_profiles.push(record.clone());
    }
    bridge.core.save_config(cfg).await?;
    Ok(serde_json::to_value(to_safe_view(bridge, &record))?)
}

async fn profile_delete(bridge: &DesktopBridge, p: AiProfileDeleteParams) -> DmcResult<Value> {
    validate_id(&p.id)?;
    let _guard = bridge.profile_lock.lock().await;
    let mut cfg = bridge.core.config_snapshot().await;
    let mut keys_to_remove = vec![format!("ai_profile:{}", p.id)];
    let before = cfg.ai_profiles.len();
    cfg.ai_profiles.retain(|item| {
        if item.id == p.id {
            if !item.cred_key.trim().is_empty() {
                keys_to_remove.push(item.cred_key.clone());
            }
            false
        } else {
            true
        }
    });
    let deleted = cfg.ai_profiles.len() != before;
    bridge.core.save_config(cfg).await?;
    if let Ok(vault) = bridge.core.vault() {
        for key in keys_to_remove {
            let _ = vault.remove(&key);
        }
    }
    Ok(json!({ "id": p.id, "deleted": deleted }))
}

async fn profile_test(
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
            Some(s) => bridge.core.vault()?.get(&s.cred_key)?,
            None => None,
        },
    };
    if let Some(sec) = &secret {
        bridge
            .core
            .redactor()
            .register("api_key", sec.expose_secret());
    }
    let url = build_completion_url(&base_url)?;
    let client = bridge.core.net_client().build_http_client_with(
        Some(Duration::from_secs(PROBE_TIMEOUT_SECS)),
        reqwest::redirect::Policy::none(),
    )?;
    let mut req = client.post(url).json(&json!({
        "model": model_id,
        "messages": [{"role": "user", "content": "ping"}],
        "max_tokens": 1,
        "stream": false,
    }));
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
        Ok(Ok(resp)) => AiProfileTestOutcome {
            ok: false,
            latency_ms,
            model_id,
            message: format!("模型服务端返回 HTTP {}", resp.status().as_u16()),
        },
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
