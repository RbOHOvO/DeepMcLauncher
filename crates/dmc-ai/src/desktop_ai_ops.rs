//! 分发桌面端 `ai.*` 指令，并在互斥锁内同步更新模型档案和凭据。

mod harness_ops;
mod memory_ops;
mod models_fetch;
mod pending_vault;
mod plugins_ops;
mod presets_ops;
mod profile_probe;
mod search_ops;
mod sessions;
mod skills_ops;

use dmc_core::storage::validate_id;
use dmc_core::{AiProfileMeta, DmcError, DmcResult, ErrorCode};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::*;
use pending_vault::{drain_pending_vault_deletes, enqueue_profile_key, PROFILE_LOCK};

use crate::profile_credentials::{canonical_origin, key_presence, load_key_async, save_key};
/// 在桌面桥接启动时重试未完成的密钥删除。
pub(crate) use pending_vault::retry_at_startup;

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
        "ai.presets_list" => {
            let _: EmptyAiParams = decode(params)?;
            presets_ops::list(bridge).await
        }
        "ai.presets_upsert" => presets_ops::upsert(bridge, decode(params)?).await,
        "ai.presets_delete" => presets_ops::delete(bridge, decode(params)?).await,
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
        "ai.profile_test" => profile_probe::profile_test(bridge, decode(params)?, cancel).await,
        "ai.profile_models" => models_fetch::profile_models(bridge, decode(params)?, cancel).await,
        "ai.session_list" => sessions::session_list(bridge, decode(params)?).await,
        "ai.session_open" => sessions::session_open(bridge, decode(params)?).await,
        "ai.session_fork" => sessions::session_fork(bridge, decode(params)?).await,
        "ai.session_delete" => harness_ops::session_delete(bridge, decode(params)?).await,
        "ai.session_compact" => harness_ops::session_compact(bridge, decode(params)?, cancel).await,
        "ai.session_search" => search_ops::session_search(bridge, decode(params)?).await,
        "ai.read_image" => search_ops::read_image(bridge, decode(params)?).await,
        "ai.memory_get" => memory_ops::memory_get(bridge, decode(params)?).await,
        "ai.memory_set" => memory_ops::memory_set(bridge, decode(params)?).await,
        "ai.send_message" => sessions::send_message(bridge, decode(params)?, cancel).await,
        "ai.cancel" => sessions::cancel_session(bridge, decode(params)?).await,
        "ai.undo_status" => sessions::undo_status(bridge, decode(params)?).await,
        "ai.undo_turn" => sessions::undo_turn(bridge, decode(params)?).await,
        "ai.evaluate_clone_diff_card" => sessions::evaluate_diff(bridge, decode(params)?).await,
        "ai.workspace_files" => harness_ops::workspace_files(bridge, decode(params)?).await,
        "ai.tools_list" => {
            let _: EmptyAiParams = decode(params)?;
            Ok(harness_ops::tools_list())
        }
        "ai.plugins_get" => {
            let _: EmptyAiParams = decode(params)?;
            plugins_ops::plugins_get(bridge).await
        }
        "ai.mcp_upsert" => plugins_ops::mcp_upsert(bridge, decode(params)?).await,
        "ai.mcp_delete" => plugins_ops::mcp_delete(bridge, decode(params)?).await,
        "ai.mcp_toggle" => plugins_ops::mcp_toggle(bridge, decode(params)?).await,
        "ai.mcp_test" => plugins_ops::mcp_test(bridge, decode(params)?, cancel).await,
        "ai.skill_upsert" => skills_ops::skill_upsert(bridge, decode(params)?).await,
        "ai.skill_delete" => skills_ops::skill_delete(bridge, decode(params)?).await,
        "ai.skill_toggle" => skills_ops::skill_toggle(bridge, decode(params)?).await,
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
        let present = key_presence(&cfg.ai_profiles, |keys| core.vault()?.get_many(keys))?;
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
        match load_key_async(core, prev, &record.base_url).await {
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
    let has_key = load_key_async(core, &record, &record.base_url)
        .await
        .is_ok_and(|key| key.is_some());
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
