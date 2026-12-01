//! 探测草稿或已保存的 MCP 服务，并仅将匹配配置修订的结果写回。

use std::collections::BTreeMap;

use dmc_core::{AppCore, DmcError, DmcResult};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{convert_transport, probe_report, with_secret_keys, STDIO_TRUST_NOTICE};
use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::AiMcpTestParams;
use crate::diary::now;
use crate::plugins::{
    load_mcp_secrets_with_binding_async, load_state_async, probe_mcp_server,
    register_secrets_in_redactor, resolve_mcp_secrets_for_target, save_state_async,
    to_safe_mcp_view, validate_plugin_id, McpProbeResult, McpServerRecord, McpServerSafeView,
    McpTransport, PLUGIN_LOCK,
};

/// 探测 MCP 服务器连通性：草稿测试只返回结果不落盘；已保存服务同步按 `config_rev` CAS 回写工具目录。
pub(in crate::desktop_ai_ops) async fn mcp_test(
    bridge: &DesktopBridge,
    p: AiMcpTestParams,
    cancel: CancellationToken,
) -> DmcResult<Value> {
    let core = &bridge.core;
    let saved_id = match p.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_plugin_id(raw)?),
        None => None,
    };
    let is_draft = saved_id.is_none() || p.transport.is_some() || p.secret_entries.is_some();
    let (saved_record, existing_secrets, existing_binding) = if let Some(ref id) = saved_id {
        let state = load_state_async(core).await?;
        let record = state.mcp_servers.into_iter().find(|s| s.id == *id);
        let (secrets, binding) = if let Some(server) = &record {
            load_mcp_secrets_with_binding_async(core, crate::plugins::credentials::key(server))
                .await?
        } else {
            (BTreeMap::new(), None)
        };
        (record, secrets, binding)
    } else {
        (None, BTreeMap::new(), None)
    };
    if !is_draft && saved_record.is_none() {
        return Err(DmcError::not_found("未找到待同步的已保存 MCP 服务器。"));
    }

    let supplied_transport = p.transport.is_some();
    let prelim_transport = if let Some(input) = p.transport {
        convert_transport(input)?
    } else if let Some(ref rec) = saved_record {
        rec.transport.clone()
    } else {
        return Err(DmcError::invalid_params(
            "请提供待测试的 MCP 服务器 ID 或连接参数。",
        ));
    };
    let secrets = resolve_mcp_secrets_for_target(
        saved_record.as_ref(),
        &existing_secrets,
        existing_binding.as_deref(),
        &prelim_transport,
        p.secret_entries.as_deref(),
    )?;
    register_secrets_in_redactor(core.redactor(), &secrets);
    let transport = if supplied_transport {
        with_secret_keys(prelim_transport, secrets.keys().cloned().collect())
    } else {
        prelim_transport
    };

    let mut outcome = probe_mcp_server(core, &transport, &secrets, &cancel).await?;
    probe_report::sanitize_probe_report(&mut outcome, core.redactor(), &secrets)?;

    let updated_view = match saved_record.as_ref() {
        Some(snapshot) if !is_draft => Some(save_probe(core, snapshot, &outcome).await?),
        _ => None,
    };

    Ok(probe_response(&transport, outcome, updated_view))
}

fn probe_response(
    transport: &McpTransport,
    outcome: McpProbeResult,
    updated_view: Option<McpServerSafeView>,
) -> Value {
    let message = match transport {
        McpTransport::Stdio { .. } => format!("{} {}", outcome.message, STDIO_TRUST_NOTICE),
        McpTransport::Http { .. } => outcome.message,
    };
    json!({
        "ok": outcome.ok,
        "latency_ms": outcome.latency_ms,
        "server_name": outcome.server_name,
        "protocol_version": outcome.protocol_version,
        "tools": outcome.tools,
        "truncated": outcome.truncated,
        "message": message,
        "server": updated_view,
    })
}

async fn save_probe(
    core: &AppCore,
    snapshot: &McpServerRecord,
    outcome: &McpProbeResult,
) -> DmcResult<McpServerSafeView> {
    let guard = PLUGIN_LOCK.lock().await;
    let mut state = load_state_async(core).await?;
    let slot = state
        .mcp_servers
        .iter_mut()
        .find(|s| s.id == snapshot.id)
        .ok_or_else(|| DmcError::conflict("MCP 服务器在同步期间已被移除。"))?;
    if slot.config_rev != snapshot.config_rev || slot.transport != snapshot.transport {
        return Err(DmcError::conflict(
            "MCP 服务器配置在探测期间已变更，请重新同步工具列表。",
        ));
    }
    slot.last_tested_at = Some(now());
    if outcome.ok {
        slot.tools_truncated = outcome.truncated;
        slot.discovered_tools = outcome.tools.clone();
        slot.tools_synced_rev = Some(slot.config_rev);
        slot.last_status = Some("connected".to_owned());
        slot.last_error = None;
    } else {
        slot.last_status = Some("error".to_owned());
        slot.last_error = Some(outcome.message.clone());
    }
    slot.updated_at = now();
    let view = to_safe_mcp_view(slot, core.redactor());
    save_state_async(core, state, guard).await?;
    Ok(view)
}
