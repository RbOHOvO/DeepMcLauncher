//! 处理会话的可重试删除，并提供手动压缩、文件引用和工具目录命令。

mod compact;
mod workspace;
pub(super) use compact::session_compact;
pub(super) use workspace::workspace_files;

use std::{fs, path::Path};

use dmc_core::storage::validate_id;
use dmc_core::{AppCore, DmcError, DmcResult};
use serde_json::{json, Value};

use super::sessions::acquire_session_op;
use crate::desktop_bridge::{DesktopBridge, SessionOpState};
use crate::desktop_schema::AiSessionDeleteParams;
use crate::diary::{
    lock_path_for_delete, session_path, DiaryEvent, SessionScope, SESSION_CREATION_LOCK,
};
use crate::diary_resume::read_session_meta;

/// 排他删除指定历史会话及其会话绑定的外置产物目录（P0-11 & P1-10）。
pub(super) async fn session_delete(
    bridge: &DesktopBridge,
    p: AiSessionDeleteParams,
) -> DmcResult<Value> {
    validate_id(&p.session_id)?;
    if let SessionScope::Instance { ref instance_id } = p.scope {
        validate_id(instance_id)?;
    }
    // 在释放登记锁前占住 Deleting 状态，并移交给实际清理任务全程持有。
    let op_guard = acquire_session_op(bridge, &p.session_id, SessionOpState::Deleting)?;
    let bridge = bridge.clone();
    let session_id = p.session_id.clone();
    let deleted = crate::blocking::run(move || {
        let _op_guard = op_guard;
        delete_session(&bridge.core, &p)
    })
    .await?;
    Ok(json!({ "session_id": session_id, "deleted": deleted }))
}

fn delete_session(core: &AppCore, params: &AiSessionDeleteParams) -> DmcResult<bool> {
    let paths = core.paths()?;
    let path = session_path(paths, &params.scope, &params.session_id)?;
    let _creation = SESSION_CREATION_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    let db = core.db()?;
    let expected_owner = serde_json::to_string(&params.scope)?;
    let owner_key = format!("ai_session_scope:{}", params.session_id);
    let deleting_key = format!("ai_session_deleting:{}", params.session_id);

    let deleting_owner = db.get(&deleting_key)?;
    if let Some(ref existing_deleting) = deleting_owner {
        if existing_deleting != &expected_owner {
            return Err(DmcError::sandbox_violation("会话 ID 已归属另一作用域"));
        }
    } else if let Some(registered_owner) = db.get(&owner_key)? {
        if registered_owner != expected_owner {
            return Err(DmcError::sandbox_violation("会话 ID 已归属另一作用域"));
        }
    }

    let writer_guard = lock_path_for_delete(&path)?;
    if writer_guard.is_none() && deleting_owner.is_none() {
        // 请求作用域内文件不存在且无待重试删除记录：立即返回，绝不跨作用域清理登记或产物。
        return Ok(false);
    }
    if writer_guard.is_some() {
        validate_cover(&path, params)?;
    }

    // 先落盘可重试删除标记，随后执行会话绑定产物清理、移除 JSONL 与消费登记，传播全部清理错误。
    db.set_with_ttl(&deleting_key, &expected_owner, None)?;
    core.artifact_store()?
        .delete_session_artifacts(&params.session_id)?;
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    drop(writer_guard);
    let _ = db.consume_once(&owner_key)?;
    let _ = db.consume_once(&deleting_key)?;
    Ok(true)
}

fn validate_cover(path: &Path, params: &AiSessionDeleteParams) -> DmcResult<()> {
    let meta = read_session_meta(path)?;
    if !matches!(
        meta,
        DiaryEvent::SessionMeta {
            scope: ref actual_scope,
            session_id: ref actual_id,
            ..
        } if actual_scope == &params.scope && actual_id == &params.session_id
    ) {
        return Err(DmcError::sandbox_violation("会话封面与请求作用域不符"));
    }
    Ok(())
}

/// 返回冻结的内置工具目录。
pub(super) fn tools_list() -> Value {
    json!({ "tools": crate::tools::catalog_descriptors() })
}
