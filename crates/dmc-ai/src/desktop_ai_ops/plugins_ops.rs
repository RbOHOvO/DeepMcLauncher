//! 桌面端 AI 插件中心（MCP 服务器 CRUD、来源绑定校验与探测同步）指令实现。

mod probe;
mod probe_report;
mod upsert;
pub(super) use probe::mcp_test;
pub(super) use upsert::mcp_upsert;

use std::sync::Arc;

use dmc_core::{DmcError, DmcResult};
use serde_json::{json, Value};

use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::*;
use crate::diary::now;
use crate::plugins::{
    load_state, to_safe_mcp_view, validate_plugin_id, validate_transport, McpTransport,
    PluginsFileState, PLUGIN_LOCK,
};

/// 同一段说明随列表与连接测试返回，玩家能在运行本地代码时看到授权边界。
const STDIO_TRUST_NOTICE: &str = concat!(
    "请仅运行你信任的本地 Stdio 程序。外部进程以当前系统用户身份运行，不受启动器沙箱约束。",
    "工具声明的只读标记仅供启动器判断权限，无法限制外部进程实际读取、写入或联网的行为。"
);

fn convert_transport(input: AiMcpTransportInput) -> DmcResult<McpTransport> {
    let raw = match input {
        AiMcpTransportInput::Http { url } => McpTransport::Http {
            url,
            header_keys: Vec::new(),
        },
        AiMcpTransportInput::Stdio { command, args } => McpTransport::Stdio {
            command,
            args,
            env_keys: Vec::new(),
        },
    };
    validate_transport(raw, Vec::new())
}

fn with_secret_keys(mut transport: McpTransport, keys: Vec<String>) -> McpTransport {
    match &mut transport {
        McpTransport::Http { header_keys, .. } => *header_keys = keys,
        McpTransport::Stdio { env_keys, .. } => *env_keys = keys,
    }
    transport
}

/// 返回内置工具目录、脱敏 MCP 服务器列表与 Skills 列表（供插件页 0ms 预热缓存一次加载）。
pub(super) async fn plugins_get(bridge: &DesktopBridge) -> DmcResult<Value> {
    let core = Arc::clone(&bridge.core);
    crate::blocking::run(move || {
        let mut state = load_state(&core)?;
        state
            .mcp_servers
            .sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        state
            .skills
            .sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        let redactor = core.redactor();
        let mcp_servers: Vec<_> = state
            .mcp_servers
            .iter()
            .map(|r| to_safe_mcp_view(r, redactor))
            .collect();
        Ok(json!({
            "builtin_tools": crate::tools::catalog_descriptors(),
            "mcp_servers": mcp_servers,
            "stdio_trust_notice": STDIO_TRUST_NOTICE,
            "skills": state.skills,
        }))
    })
    .await
}

/// 删除、重建和重新启用都必须使用新的授权修订。旧文件可能尚未记录全局水位。
fn advance_config_rev(state: &mut PluginsFileState) -> DmcResult<u64> {
    let next = state
        .mcp_servers
        .iter()
        .map(|s| s.config_rev)
        .fold(state.last_config_rev, u64::max)
        .checked_add(1)
        .ok_or_else(|| DmcError::conflict("MCP 授权修订号已达上限。"))?;
    state.last_config_rev = next;
    Ok(next)
}

/// 删除 MCP 服务器配置并同步清理加密凭据箱条目。
pub(super) async fn mcp_delete(
    bridge: &DesktopBridge,
    p: AiPluginDeleteParams,
) -> DmcResult<Value> {
    let id = validate_plugin_id(&p.id)?;
    let guard = PLUGIN_LOCK.lock().await;
    let core = &bridge.core;
    let deleted = {
        let core = Arc::clone(core);
        let id = id.clone();
        crate::blocking::run(move || {
            let mut state = load_state(&core)?;
            let _guard = guard;
            let previous = state
                .mcp_servers
                .iter()
                .find(|s| s.id == id)
                .map(crate::plugins::credentials::key);
            let mut max_deleted_rev = 0u64;
            let before = state.mcp_servers.len();
            state.mcp_servers.retain(|s| {
                if s.id == id {
                    max_deleted_rev = max_deleted_rev.max(s.config_rev);
                    false
                } else {
                    true
                }
            });
            let deleted = state.mcp_servers.len() < before;
            if deleted {
                state.last_config_rev = state.last_config_rev.max(max_deleted_rev);
                crate::plugins::credentials::publish(
                    &core,
                    &state,
                    &id,
                    previous,
                    &Default::default(),
                    "",
                )?;
            }
            Ok(deleted)
        })
        .await?
    };

    Ok(json!({ "id": id, "deleted": deleted }))
}

/// 切换 MCP 服务器启停状态。
pub(super) async fn mcp_toggle(
    bridge: &DesktopBridge,
    p: AiPluginToggleParams,
) -> DmcResult<Value> {
    let id = validate_plugin_id(&p.id)?;
    let guard = PLUGIN_LOCK.lock().await;
    let core = Arc::clone(&bridge.core);
    let enabled = p.enabled;
    let view = crate::blocking::run(move || {
        let mut state = load_state(&core)?;
        let index = state
            .mcp_servers
            .iter()
            .position(|s| s.id == id)
            .ok_or_else(|| DmcError::not_found(format!("未找到 MCP 服务器「{id}」。")))?;
        let _guard = guard;
        let previous = crate::plugins::credentials::key(&state.mcp_servers[index]);
        let (secrets, binding) = crate::plugins::load_mcp_secrets_with_binding(&core, &previous)?;
        if state.mcp_servers[index].enabled != enabled {
            // 先禁用再启用是新的授权。旧会话即使错过禁用期间，也不能重新获得执行许可。
            let next = advance_config_rev(&mut state)?;
            let slot = &mut state.mcp_servers[index];
            if !slot.discovered_tools.is_empty()
                && slot
                    .tools_synced_rev
                    .is_none_or(|rev| rev == slot.config_rev)
            {
                slot.tools_synced_rev = Some(next);
            }
            slot.config_rev = next;
            slot.versioned_credentials = true;
        }
        let slot = &mut state.mcp_servers[index];
        slot.enabled = enabled;
        slot.updated_at = now();
        let view = to_safe_mcp_view(slot, core.redactor());
        crate::plugins::credentials::publish(
            &core,
            &state,
            &id,
            Some(previous),
            &secrets,
            binding.as_deref().unwrap_or(""),
        )?;
        Ok(view)
    })
    .await?;
    Ok(serde_json::to_value(view)?)
}
