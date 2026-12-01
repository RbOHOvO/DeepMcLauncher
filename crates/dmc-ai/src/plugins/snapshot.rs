//! 开聊时把可见工具变成可持久化的清单。传输地址、命令行和凭据不进入日记。

use dmc_core::security::RedactionExit;
use dmc_core::{AppCore, DmcResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{load_state, McpBoundTool, McpServerRecord};
use crate::diary::{redact_value, str_needs_redaction};

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod tests;

/// 封面中只记录工具说明与执行期核对用的指纹，数组顺序同时决定同名编码冲突的后缀。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct McpToolSnapshot {
    #[serde(default)]
    pub(crate) builtin_catalog_version: crate::tools::BuiltinCatalogVersion,
    pub(crate) bindings: Vec<McpBoundTool>,
}

/// 老版配置没有同步修订号；其非空清单仍受当前绑定指纹保护。
pub(super) fn is_synced(server: &McpServerRecord) -> bool {
    server.enabled
        && !server.discovered_tools.is_empty()
        && server
            .tools_synced_rev
            .is_none_or(|rev| rev == server.config_rev)
}

/// 凭据箱的 HTTP 绑定按 origin 复用，但会话授权精确到 URL 路径、查询串和完整参数序列。
/// 同修订重新同步时，工具描述、Schema 或只读声明变化也使旧授权失效。
pub(super) fn manifest_digest(server: &McpServerRecord) -> DmcResult<String> {
    let mut digest = Sha256::new();
    serde_json::to_writer(
        &mut digest,
        &(
            &server.id,
            &server.transport,
            server.read_only,
            &server.discovered_tools,
        ),
    )?;
    Ok(hex::encode(digest.finalize()))
}

/// 仅在创建或分叉时读取实时配置；只收录能保留真实派发身份的脱敏工具。
pub(crate) fn freeze_mcp_snapshot(core: &AppCore) -> DmcResult<McpToolSnapshot> {
    let mut servers = load_state(core)?.mcp_servers;
    servers.retain(is_synced);
    let secret_filters = super::storage::manifest_secret_filters(core, &servers)?;
    servers.sort_by(|a, b| a.id.cmp(&b.id));
    let redactor = core.redactor();
    let count = servers.iter().map(|s| s.discovered_tools.len()).sum();
    let mut bindings = Vec::with_capacity(count);
    for mut server in servers {
        let digest = manifest_digest(&server)?;
        server.discovered_tools.sort_by(|a, b| a.name.cmp(&b.name));
        // 服务专用词典只做一次。之后由两种全局出口分别检查协议用途与日记持久化。
        let checks = secret_filters
            .get(&server.id)
            .map(|r| (r, RedactionExit::ToolResult))
            .into_iter()
            .chain([
                (redactor.as_ref(), RedactionExit::LlmRequest),
                (redactor.as_ref(), RedactionExit::SessionJsonl),
            ]);
        if checks
            .clone()
            .any(|(r, exit)| str_needs_redaction(r, exit, &server.id))
        {
            continue;
        }
        let mut display_name = server.name;
        for (r, exit) in checks.clone() {
            display_name = r.redact_for_exit(exit, &display_name);
        }
        for mut tool in server.discovered_tools {
            // 名称是 RPC 路由的一部分。若名称含密钥，隐藏该工具可避免脱敏后误调另一个同名工具。
            if checks
                .clone()
                .any(|(r, exit)| str_needs_redaction(r, exit, &tool.name))
            {
                continue;
            }
            for (r, exit) in checks.clone() {
                tool.description = r.redact_for_exit(exit, &tool.description);
                redact_value(r, exit, &mut tool.input_schema)?;
            }
            bindings.push(McpBoundTool {
                server_id: server.id.clone(),
                server_name: display_name.clone(),
                server_config_rev: server.config_rev,
                manifest_sha256: digest.clone(),
                server_read_only: server.read_only,
                orig_tool_name: tool.name,
                description: tool.description,
                input_schema: tool.input_schema,
                read_only: server.read_only && tool.read_only,
            });
        }
    }
    Ok(McpToolSnapshot {
        builtin_catalog_version: crate::tools::BuiltinCatalogVersion::V2,
        bindings,
    })
}

#[cfg(test)]
pub(crate) fn active_mcp_bindings(core: &AppCore) -> Vec<McpBoundTool> {
    freeze_mcp_snapshot(core).unwrap().bindings
}
