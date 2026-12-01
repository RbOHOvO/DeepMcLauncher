//! 清洗不可信 MCP 探测回包，同一份安全清单用于草稿预览、正式同步与磁盘持久化。

use std::collections::BTreeMap;

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::DmcResult;

use crate::diary::{redact_value, str_needs_redaction};
use crate::plugins::McpProbeResult;

/// 插件可将收到的认证头或环境变量回显在任意元数据字段；成功回包也必须先过出口脱敏。
pub(super) fn sanitize_probe_report(
    report: &mut McpProbeResult,
    redactor: &Redactor,
    secrets: &BTreeMap<String, String>,
) -> DmcResult<()> {
    if let Some(local) = crate::plugins::metadata_secret_filter(secrets)? {
        sanitize_fields(report, &local)?;
    }
    sanitize_fields(report, redactor)?;
    if report.truncated {
        report
            .message
            .push_str("（已到达探测上限，工具列表不完整）");
    }
    Ok(())
}

fn sanitize_fields(report: &mut McpProbeResult, redactor: &Redactor) -> DmcResult<()> {
    let exit = RedactionExit::ToolResult;
    for field in [&mut report.server_name, &mut report.protocol_version]
        .into_iter()
        .flatten()
    {
        *field = redactor.redact_for_exit(exit, field);
    }
    // 工具名称同时承担协议路由；若其中夹带凭据，改名会把未来调用发往错误目标。
    report
        .tools
        .retain(|tool| !str_needs_redaction(redactor, exit, &tool.name));
    for tool in &mut report.tools {
        tool.description = redactor.redact_for_exit(exit, &tool.description);
        redact_value(redactor, exit, &mut tool.input_schema)?;
    }
    report.message = if report.ok {
        format!(
            "已连接 {}，同步 {} 个工具（{} ms）",
            report.server_name.as_deref().unwrap_or("MCP 服务"),
            report.tools.len(),
            report.latency_ms,
        )
    } else {
        redactor.redact_for_exit(exit, &report.message)
    };
    Ok(())
}

#[cfg(test)]
#[path = "probe_report_tests.rs"]
mod tests;
