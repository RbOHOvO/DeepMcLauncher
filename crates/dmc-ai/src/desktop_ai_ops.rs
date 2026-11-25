//! 桌面端 `ai.*` 指令路由与模型档案 CRUD / 连通探针实现。

mod pending_vault;
mod sessions;

use std::time::{Duration, Instant};

use dmc_core::security::RedactionExit;
use dmc_core::storage::validate_id;
use dmc_core::{AiProfileMeta, DmcError, DmcResult, ErrorCode, RedactedSecret};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::*;
use pending_vault::{drain_pending_vault_deletes, enqueue_profile_key, PROFILE_LOCK};

use crate::profile_credentials::{
    canonical_origin, completion_url, key_presence, load_key, save_key,
};
/// 在桌面桥接启动时重试未完成的密钥删除。
pub(crate) use pending_vault::retry_at_startup;

const PROBE_TIMEOUT_SECS: u64 = 15;

/// 将工作台桌面命令分发给类型化的处理函数。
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
        "ai.profile_upsert" => {
            let bridge = bridge.clone();
            let p = decode(params)?;
            tokio::spawn(async move { profile_upsert(&bridge, p, cancel).await })
                .await
                .map_err(|_| DmcError::internal("模型档案保存任务异常结束"))?
        }
        "ai.profile_delete" => {
            let bridge = bridge.clone();
            let p = decode(params)?;
            tokio::spawn(async move { profile_delete(&bridge, p, cancel).await })
                .await
                .map_err(|_| DmcError::internal("模型档案删除任务异常结束"))?
        }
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

fn to_safe_view(meta: AiProfileMeta, has_api_key: bool) -> AiProfileSafeView {
    AiProfileSafeView {
        id: meta.id,
        name: meta.name,
        base_url: meta.base_url,
        model_id: meta.model_id,
        role: meta.role,
        context_window: meta.context_window,
        reasoning_replay_policy: meta.reasoning_replay_policy,
        is_active: meta.is_active,
        has_api_key,
    }
}

async fn profile_list(bridge: &DesktopBridge) -> DmcResult<Value> {
    let cfg = bridge.core.config_snapshot().await;
    let core = bridge.core.clone();
    let profiles = crate::blocking::run(move || {
        let present = key_presence(&cfg.ai_profiles, |keys| core.vault()?.get_many(keys));
        Ok(cfg
            .ai_profiles
            .into_iter()
            .zip(present)
            .map(|(meta, has_key)| to_safe_view(meta, has_key))
            .collect::<Vec<_>>())
    })
    .await?;
    Ok(json!({ "ai_enabled": cfg.ai_enabled, "profiles": profiles }))
}

async fn profile_upsert(
    bridge: &DesktopBridge,
    p: AiProfileUpsertParams,
    cancel: CancellationToken,
) -> DmcResult<Value> {
    validate_id(&p.id)?;
    let name = p.name.trim();
    let model_id = p.model_id.trim();
    let role = p.role.trim();
    if name.is_empty() || model_id.is_empty() || role.is_empty() || p.context_window < 1024 {
        return Err(DmcError::invalid_params(
            "模型名称、模型 ID、角色不能为空，且上下文窗口至少为 1024。",
        ));
    }
    let origin = canonical_origin(&p.base_url)?;
    let _guard = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(DmcError::cancelled("模型档案操作尚未提交。")),
        lock = PROFILE_LOCK.lock() => lock,
    };
    let core = &bridge.core;
    let current = core.config_snapshot().await;
    let previous = current.ai_profiles.iter().find(|item| item.id == p.id);
    let supplied_key = p
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    let mut record = AiProfileMeta {
        id: p.id,
        name: name.to_owned(),
        base_url: p.base_url.trim().to_owned(),
        model_id: model_id.to_owned(),
        cred_key: String::new(),
        role: role.to_owned(),
        context_window: p.context_window,
        reasoning_replay_policy: p.reasoning_replay_policy,
        is_active: p.is_active,
    };
    if let Some(raw) = supplied_key {
        record.cred_key = format!("ai_profile:{}:{}", record.id, Ulid::new());
        // 新密钥先记入队列，崩溃后可一并清理从未提交的密钥。
        enqueue_profile_key(core, &record.cred_key)?;
        save_key(core.vault()?, &record.cred_key, origin.clone(), raw).await?;
    } else if let Some(prev) =
        previous.filter(|prev| canonical_origin(&prev.base_url).is_ok_and(|old| old == origin))
    {
        match load_key(core, prev, &record.base_url) {
            Ok(Some(_)) => record.cred_key.clone_from(&prev.cred_key),
            Ok(None) => {}
            Err(error) if error.code == ErrorCode::InvalidParams => {}
            Err(error) => return Err(error),
        }
    }
    let superseded = previous
        .map(|prev| prev.cred_key.as_str())
        .filter(|key| *key != record.cred_key)
        .unwrap_or_default();
    enqueue_profile_key(core, superseded)?;

    let commit = core
        .mutate_config(|cfg| {
            if cfg.ai_profiles.iter().find(|item| item.id == record.id) != previous {
                return Err(DmcError::conflict("模型档案在保存前已变更。"));
            }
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
            Ok(())
        })
        .await;

    if let Err(error) = commit {
        if supplied_key.is_some() {
            let _ = drain_pending_vault_deletes(core).await;
        }
        return Err(error);
    }
    if core.paths().is_ok() {
        drain_pending_vault_deletes(core).await?;
    }
    let has_key = load_key(core, &record, &record.base_url).is_ok_and(|key| key.is_some());
    Ok(serde_json::to_value(to_safe_view(record, has_key))?)
}

async fn profile_delete(
    bridge: &DesktopBridge,
    p: AiProfileDeleteParams,
    cancel: CancellationToken,
) -> DmcResult<Value> {
    validate_id(&p.id)?;
    let _guard = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(DmcError::cancelled("模型档案操作尚未提交。")),
        lock = PROFILE_LOCK.lock() => lock,
    };
    let core = &bridge.core;
    let current = core.config_snapshot().await;
    let previous = current.ai_profiles.iter().find(|item| item.id == p.id);
    let key = previous.map_or("", |profile| profile.cred_key.as_str());
    enqueue_profile_key(core, key)?;
    core.mutate_config(|cfg| {
        let index = cfg.ai_profiles.iter().position(|item| item.id == p.id);
        if index.map(|index| &cfg.ai_profiles[index]) != previous {
            return Err(DmcError::conflict("模型档案在删除前已变更。"));
        }
        if let Some(index) = index {
            cfg.ai_profiles.remove(index);
        }
        Ok(())
    })
    .await?;
    if core.paths().is_ok() {
        drain_pending_vault_deletes(core).await?;
    }
    Ok(json!({ "id": p.id, "deleted": previous.is_some() }))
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
            Some(s) => load_key(&bridge.core, s, &base_url)?,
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
