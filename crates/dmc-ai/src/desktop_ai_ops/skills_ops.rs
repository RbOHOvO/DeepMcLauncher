//! 桌面端 AI 插件中心 Skills 技能 CRUD 指令实现。

use std::sync::Arc;

use dmc_core::{DmcError, DmcResult};
use serde_json::{json, Value};

use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::*;
use crate::diary::now;
use crate::plugins::{
    build_skill_record, load_state, parse_skill_md, save_state, slugify_plugin_id,
    validate_plugin_id, PLUGIN_LOCK,
};

/// 新增、更新或通过 `SKILL.md` 导入 Skill 技能。
pub(super) async fn skill_upsert(
    bridge: &DesktopBridge,
    p: AiSkillUpsertParams,
) -> DmcResult<Value> {
    let record = if let Some(raw_md) = p
        .raw_skill_md
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let parsed = parse_skill_md(raw_md)?;
        let id =
            p.id.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or(parsed.id);
        let name = p
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or(parsed.name);
        let description = p
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or(parsed.description);
        let triggers = p.triggers.unwrap_or(parsed.triggers);
        build_skill_record(
            id,
            name,
            description,
            p.enabled,
            p.scope,
            triggers,
            parsed.instructions,
        )?
    } else {
        let name = p.name.unwrap_or_default();
        let id =
            p.id.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| slugify_plugin_id(&name));
        build_skill_record(
            id,
            name,
            p.description.unwrap_or_default(),
            p.enabled,
            p.scope,
            p.triggers.unwrap_or_default(),
            p.instructions.unwrap_or_default(),
        )?
    };

    let guard = PLUGIN_LOCK.lock().await;
    let core = Arc::clone(&bridge.core);
    let saved = crate::blocking::run(move || {
        let _guard = guard;
        let mut state = load_state(&core)?;
        if let Some(slot) = state.skills.iter_mut().find(|s| s.id == record.id) {
            if p.create_only {
                return Err(DmcError::conflict("Skill ID 已存在。"));
            }
            *slot = record.clone();
        } else {
            state.skills.push(record.clone());
        }
        save_state(&core, &state)?;
        Ok(record)
    })
    .await?;
    Ok(serde_json::to_value(saved)?)
}

/// 删除指定 Skill 技能。
pub(super) async fn skill_delete(
    bridge: &DesktopBridge,
    p: AiPluginDeleteParams,
) -> DmcResult<Value> {
    let id = validate_plugin_id(&p.id)?;
    let guard = PLUGIN_LOCK.lock().await;
    let core = Arc::clone(&bridge.core);
    let target = id.clone();
    let deleted = crate::blocking::run(move || {
        let _guard = guard;
        let mut state = load_state(&core)?;
        let before = state.skills.len();
        state.skills.retain(|s| s.id != target);
        let deleted = state.skills.len() < before;
        if deleted {
            save_state(&core, &state)?;
        }
        Ok(deleted)
    })
    .await?;
    Ok(json!({ "id": id, "deleted": deleted }))
}

/// 切换指定 Skill 技能启停状态。
pub(super) async fn skill_toggle(
    bridge: &DesktopBridge,
    p: AiPluginToggleParams,
) -> DmcResult<Value> {
    let id = validate_plugin_id(&p.id)?;
    let guard = PLUGIN_LOCK.lock().await;
    let core = Arc::clone(&bridge.core);
    let enabled = p.enabled;
    let updated = crate::blocking::run(move || {
        let _guard = guard;
        let mut state = load_state(&core)?;
        let slot = state
            .skills
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| DmcError::not_found(format!("未找到 Skill「{id}」。")))?;
        slot.enabled = enabled;
        slot.updated_at = now();
        let updated = slot.clone();
        save_state(&core, &state)?;
        Ok(updated)
    })
    .await?;
    Ok(serde_json::to_value(updated)?)
}
