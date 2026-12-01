//! 外部 MCP 分发的两处授权检查。目录冻结保障模型前缀稳定，执行许可取决于实时配置。

use std::sync::atomic::Ordering;

use dmc_core::{DmcError, DmcResult, ErrorCode};
use serde_json::Value;

use super::{execute::Executed, BatchContext, ToolBatchScheduler};
use crate::plugins::{check_live_mcp_binding, execute_mcp_tool, McpBoundTool, MCP_REVOKED_MESSAGE};

impl ToolBatchScheduler {
    pub(super) async fn check_mcp_before_approval(
        &self,
        turn: &BatchContext<'_>,
        binding: &McpBoundTool,
    ) -> DmcResult<()> {
        check_live_mcp_binding(&self.core, binding)
            .await
            .inspect_err(|err| mark_revocation(turn, err))
    }

    /// 执行入口会在同一授权检查中取出传输与凭据。审批窗口打开期间的撤权同样有效。
    pub(super) async fn dispatch_mcp(
        &self,
        turn: &BatchContext<'_>,
        binding: &McpBoundTool,
        args: &Value,
    ) -> DmcResult<Executed> {
        let value = execute_mcp_tool(&self.core, binding, args, &turn.cancel)
            .await
            .inspect_err(|err| mark_revocation(turn, err))?;
        Ok(Executed {
            is_error: value.get("ok").and_then(Value::as_bool) == Some(false),
            value,
            ..Default::default()
        })
    }
}

fn mark_revocation(turn: &BatchContext<'_>, error: &DmcError) {
    if error.code == ErrorCode::Conflict && error.message == MCP_REVOKED_MESSAGE {
        // join_all 收齐本批调用后读取一次标志；记录撤权错误的同时保留玩家真实的审批决议。
        turn.mcp_revoked.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
#[path = "execute_mcp_tests.rs"]
mod tests;
