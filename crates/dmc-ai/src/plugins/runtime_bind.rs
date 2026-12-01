//! 会话级 MCP 工具冻结、作用域 Skills 收集与授权后工具调用执行。

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{AppCore, DmcError, DmcResult};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::snapshot::{is_synced, manifest_digest};
use super::{
    load_mcp_secrets_with_binding, load_state, mcp_client::call_bound_tool,
    mcp_transport_binding_key, register_secrets_in_redactor, McpBoundTool, McpServerRecord,
    SkillRecord, PLUGIN_LOCK,
};
use crate::diary::SessionScope;

const MAX_ACTIVE_SKILLS_TOTAL_BYTES: usize = 48 * 1024;

/// 收集适用于当前会话作用域的已启用 Skills，写入第 2 层冻结上下文；无启用项时返回 `None`。
pub(crate) fn active_skills_for_scope(
    core: &AppCore,
    scope: &SessionScope,
    redactor: &Redactor,
) -> Option<Value> {
    let state = load_state(core).ok()?;
    let mut matched: Vec<SkillRecord> = state
        .skills
        .into_iter()
        .filter(|s| s.enabled && (s.scope == SessionScope::Global || &s.scope == scope))
        .collect();
    if matched.is_empty() {
        return None;
    }
    matched.sort_by(|a, b| a.id.cmp(&b.id));
    let mut total_bytes = 0usize;
    let mut items = Vec::new();
    for skill in matched {
        let body = redactor.redact_for_exit(RedactionExit::LlmRequest, &skill.instructions);
        if total_bytes + body.len() > MAX_ACTIVE_SKILLS_TOTAL_BYTES {
            break;
        }
        total_bytes += body.len();
        items.push(json!({
            "id": skill.id,
            "name": redactor.redact_for_exit(RedactionExit::LlmRequest, &skill.name),
            "description": redactor.redact_for_exit(RedactionExit::LlmRequest, &skill.description),
            "triggers": skill.triggers,
            "instructions": body,
        }));
    }
    (!items.is_empty()).then_some(Value::Array(items))
}

/// 配置失效是不可重试的权限错误。调度器记录真实结果后立即结束本轮。
pub(crate) const MCP_REVOKED_MESSAGE: &str =
    "该 MCP 服务已被禁用、移除或配置已变更，请新建或分叉会话后重新授权使用。";

/// 只检查本次请求的服务。与冻结入口共用启用/同步条件，避免每次调用重建所有服务的 Schema。
fn live_server(core: &AppCore, binding: &McpBindingIdentity) -> DmcResult<McpServerRecord> {
    let revoked = || DmcError::conflict(MCP_REVOKED_MESSAGE);
    let server = load_state(core)?
        .mcp_servers
        .into_iter()
        .find(|server| server.id == binding.server_id && is_synced(server))
        .ok_or_else(revoked)?;
    // 同 ID 删除重建由全局修订水位阻断；同修订下手改命令、参数或 URL 也必须失效。
    if server.config_rev != binding.rev || manifest_digest(&server)? != binding.digest {
        return Err(revoked());
    }
    let tool = server
        .discovered_tools
        .iter()
        .find(|tool| tool.name == binding.name)
        .ok_or_else(revoked)?;
    if binding.trusted_read && !(server.read_only && tool.read_only) {
        return Err(revoked());
    }
    Ok(server)
}

/// 给阻塞池传递授权所需的小字段，避免为一次校验克隆完整参数树。
struct McpBindingIdentity {
    server_id: String,
    rev: u64,
    digest: String,
    name: String,
    trusted_read: bool,
}

impl From<&McpBoundTool> for McpBindingIdentity {
    fn from(binding: &McpBoundTool) -> Self {
        Self {
            server_id: binding.server_id.clone(),
            rev: binding.server_config_rev,
            digest: binding.manifest_sha256.clone(),
            name: binding.orig_tool_name.clone(),
            trusted_read: binding.server_read_only && binding.read_only,
        }
    }
}

/// 在弹出写入审批前拒绝已失效的工具，避免要求玩家批准无法派发的调用。
pub(crate) async fn check_live_mcp_binding(
    core: &AppCore,
    binding: &McpBoundTool,
) -> DmcResult<()> {
    let core = core.clone();
    let identity = McpBindingIdentity::from(binding);
    crate::blocking::run(move || live_server(&core, &identity).map(drop)).await
}

/// 在最终派发边界重读实时授权。等待审批期间发生的撤权同样有效。
pub(crate) async fn execute_mcp_tool(
    core: &AppCore,
    binding: &McpBoundTool,
    arguments: &Value,
    cancel: &CancellationToken,
) -> DmcResult<Value> {
    // 与桌面配置提交共用短锁。Stdio 在 spawn 后立即释放，慢速握手不阻塞后续撤权。
    let guard = PLUGIN_LOCK.lock().await;
    let (transport, secrets) = {
        let core = core.clone();
        let identity = McpBindingIdentity::from(binding);
        crate::blocking::run(move || {
            let server = live_server(&core, &identity)?;
            let expected_binding = mcp_transport_binding_key(&server.transport)?;
            let (secrets, saved_binding) =
                load_mcp_secrets_with_binding(&core, &super::credentials::key(&server))?;
            if !secrets.is_empty() && saved_binding.as_deref() != Some(expected_binding.as_str()) {
                return Err(DmcError::invalid_params(format!(
                    "MCP 服务器「{}」凭据来源无法确认，请重新保存密钥。",
                    server.name
                )));
            }
            register_secrets_in_redactor(core.redactor(), &secrets);
            Ok((server.transport, secrets))
        })
        .await?
    };
    call_bound_tool(
        core,
        &transport,
        &secrets,
        &binding.orig_tool_name,
        arguments,
        cancel,
        Some(guard),
    )
    .await
}
