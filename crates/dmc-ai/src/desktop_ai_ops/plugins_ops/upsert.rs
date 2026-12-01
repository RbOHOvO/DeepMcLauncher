//! 校验凭据与传输目标的绑定，保存 MCP 服务配置及对应的授权修订。

use std::sync::Arc;

use dmc_core::{DmcError, DmcResult};
use serde_json::Value;

use super::{advance_config_rev, convert_transport, with_secret_keys};
use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::AiMcpUpsertParams;
use crate::diary::now;
use crate::plugins::{
    load_mcp_secrets_with_binding_async, load_state_async, mcp_transport_binding_key,
    resolve_mcp_secrets_for_target, slugify_plugin_id, to_safe_mcp_view,
    validate_plaintext_transport, validate_plugin_id, McpServerRecord, PLUGIN_LOCK,
};

/// 新增或更新 MCP 服务器配置（先校验目的地变更与凭据绑定，再合并写入 `credentials.enc` 与 `ai_plugins.json`）。
pub(in crate::desktop_ai_ops) async fn mcp_upsert(
    bridge: &DesktopBridge,
    p: AiMcpUpsertParams,
) -> DmcResult<Value> {
    let (id, name) = server_identity(&p)?;
    let guard = PLUGIN_LOCK.lock().await;
    let core = &bridge.core;
    let mut state = load_state_async(core).await?;
    let index = state.mcp_servers.iter().position(|s| s.id == id);
    if p.create_only && index.is_some() {
        return Err(DmcError::conflict("MCP 服务器 ID 已存在。"));
    }
    // A legacy record can fail manifest validation. Check the other records before
    // updating the vault so rejection preserves the old credential/transport pair.
    for other in state.mcp_servers.iter().filter(|server| server.id != id) {
        validate_plaintext_transport(&other.transport)?;
    }
    let existing = index.map(|i| &state.mcp_servers[i]);
    let previous = existing.map(crate::plugins::credentials::key);
    let (existing_secrets, existing_binding) = if let Some(key) = previous.clone() {
        load_mcp_secrets_with_binding_async(core, key).await?
    } else {
        Default::default()
    };

    // 先校验目标传输与凭据来源绑定，目的地变化且请求复用旧密钥时在写入前直接拒绝。
    let prelim_transport = convert_transport(p.transport)?;
    let merged_secrets = resolve_mcp_secrets_for_target(
        existing,
        &existing_secrets,
        existing_binding.as_deref(),
        &prelim_transport,
        p.secret_entries.as_deref(),
    )?;
    let secret_keys: Vec<String> = merged_secrets.keys().cloned().collect();
    let transport = with_secret_keys(prelim_transport, secret_keys);
    let target_binding = mcp_transport_binding_key(&transport)?;

    let transport_changed = existing.is_none_or(|prev| prev.transport != transport);
    let security_changed = transport_changed
        || existing.is_none_or(|prev| prev.read_only != p.read_only || prev.enabled != p.enabled)
        || merged_secrets != existing_secrets;
    let config_rev = if security_changed {
        advance_config_rev(&mut state)?
    } else {
        existing.map_or(1, |prev| prev.config_rev)
    };

    let mut record = McpServerRecord {
        id: id.clone(),
        versioned_credentials: true,
        name,
        description: p.description.trim().to_owned(),
        enabled: p.enabled,
        transport,
        read_only: p.read_only,
        config_rev,
        tools_synced_rev: None,
        discovered_tools: Vec::new(),
        tools_truncated: false,
        last_status: None,
        last_error: None,
        last_tested_at: None,
        updated_at: now(),
    };
    if let Some(previous) = index.filter(|_| !transport_changed) {
        retain_probe(&mut record, &mut state.mcp_servers[previous]);
    }

    let index = if let Some(i) = index {
        state.mcp_servers[i] = record;
        i
    } else {
        state.mcp_servers.push(record);
        state.mcp_servers.len() - 1
    };
    let core = Arc::clone(core);
    crate::blocking::run(move || {
        let _guard = guard;
        crate::plugins::credentials::publish(
            &core,
            &state,
            &id,
            previous,
            &merged_secrets,
            &target_binding,
        )?;
        Ok(serde_json::to_value(to_safe_mcp_view(
            &state.mcp_servers[index],
            core.redactor(),
        ))?)
    })
    .await
}

fn server_identity(p: &AiMcpUpsertParams) -> DmcResult<(String, String)> {
    let name = p.name.trim().to_owned();
    if name.is_empty() || name.len() > 80 {
        return Err(DmcError::invalid_params(
            "MCP 服务器名称不能为空且不超过 80 字。",
        ));
    }
    let raw_id =
        p.id.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| slugify_plugin_id(&name));
    let id = validate_plugin_id(&raw_id)?;

    Ok((id, name))
}

// A saved probe belongs to one transport. Only a catalog synced to the previous
// revision can be carried forward as synced to the new authorization.
fn retain_probe(record: &mut McpServerRecord, previous: &mut McpServerRecord) {
    if previous
        .tools_synced_rev
        .is_none_or(|rev| rev == previous.config_rev)
    {
        record.tools_truncated = previous.tools_truncated;
        record.discovered_tools = std::mem::take(&mut previous.discovered_tools);
        record.tools_synced_rev =
            (!record.discovered_tools.is_empty()).then_some(record.config_rev);
    }
    record.last_status = previous.last_status.take();
    record.last_error = previous.last_error.take();
    record.last_tested_at = previous.last_tested_at;
}
