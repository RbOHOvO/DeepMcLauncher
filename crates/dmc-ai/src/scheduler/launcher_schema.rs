//! 导出经过 AI 安全策略筛选的启动器指令及其参数，供模型按需查询。

use dmc_core::commands::export_command_schemas;
use dmc_core::{DmcError, DmcResult};
use serde_json::{json, Value};

use super::policy::{
    direct_tool_redirect, is_ai_denylisted, is_conditional_l3_command, is_read_only_command,
    is_static_l3_command,
};
use crate::tools::{catalog_descriptors, FrozenTools};

fn access_mode_label(cmd: &str) -> &'static str {
    if matches!(cmd, "mc.export_script" | "mod.bisect") {
        "conditional"
    } else if is_read_only_command(cmd, None) {
        "read_only"
    } else {
        "mutating"
    }
}

/// 执行只读 `launcher.schema`：列出受允许的启动器指令目录或返回单条指令的完整 JSON Schema。
pub(super) fn launcher_schema_payload(tools: &FrozenTools, args: &Value) -> DmcResult<Value> {
    let opt_str = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let command = opt_str("command");
    let prefix = opt_str("prefix");

    if let Some(cmd) = command {
        if is_ai_denylisted(cmd) {
            return Err(DmcError::sandbox_violation(
                "该指令因涉及明文凭据或内部审批不对 AI 开放，请引导玩家在启动器界面操作。",
            ));
        }
        let direct_tool = direct_tool_redirect(cmd);
        if direct_tool.is_some_and(|name| tools.parameters(name).is_none()) {
            return Err(DmcError::not_found(
                "当前会话冻结目录中没有此工具，请开启新会话。",
            ));
        }
        let mut entry = match export_command_schemas(Some(cmd)) {
            Ok(mut schemas) => schemas
                .remove(cmd)
                .ok_or_else(|| DmcError::not_found(format!("未知启动器指令 {cmd}")))?,
            Err(err) => {
                let Some(tool_name) = direct_tool else {
                    return Err(err);
                };
                let desc = catalog_descriptors()
                    .into_iter()
                    .find(|d| d.command == cmd)
                    .map(|d| d.description)
                    .unwrap_or_default();
                let params = tools.parameters(tool_name).cloned().ok_or(err)?;
                json!({
                    "command": cmd,
                    "description": desc,
                    "risk_policy": "safe",
                    "offline_supported": true,
                    "params_schema": params,
                })
            }
        };
        let mut note = None;
        if let Some(tool_name) = direct_tool {
            if let Some(ai_params) = tools.parameters(tool_name).cloned() {
                entry["params_schema"] = ai_params;
            }
            note = Some(format!(
                "该指令为内置一等工具，请直接调用 `{tool_name}` 并遵循此处返回的 AI 工具参数 schema，勿经 launcher.invoke 调用。"
            ));
        }
        let l3_mode = if is_static_l3_command(cmd, None) {
            json!(true)
        } else if is_conditional_l3_command(cmd) {
            json!("conditional")
        } else {
            json!(false)
        };
        let mut out = json!({
            "command": cmd,
            "direct_tool": direct_tool,
            "access_mode": access_mode_label(cmd),
            "requires_l3": l3_mode,
            "schema": entry,
        });
        if let Some(text) = note {
            out["note"] = Value::String(text);
        }
        return Ok(out);
    }

    let mut schemas = export_command_schemas(None)?;
    if tools.cmd_to_tool.contains_key("mod.bisect") {
        schemas.insert(
            "mod.bisect".into(),
            json!({"description":"在隔离副本中二分定位模组故障","risk_policy":"safe"}),
        );
    }
    let filtered: Vec<_> = schemas
        .into_iter()
        .filter(|(cmd, _)| !is_ai_denylisted(cmd))
        .filter(|(cmd, _)| {
            direct_tool_redirect(cmd).is_none_or(|name| tools.parameters(name).is_some())
        })
        .filter(|(cmd, _)| prefix.is_none_or(|p| cmd.starts_with(p)))
        .collect();
    let count = filtered.len();
    let commands = if prefix.is_some() {
        Value::Array(
            filtered
                .into_iter()
                .map(|(cmd, entry)| {
                    json!({
                        "command": cmd,
                        "description": entry["description"],
                        "risk_policy": entry["risk_policy"],
                        "access_mode": access_mode_label(&cmd),
                        "direct_tool": direct_tool_redirect(&cmd),
                    })
                })
                .collect(),
        )
    } else {
        let mut map = serde_json::Map::with_capacity(count);
        for (cmd, entry) in filtered {
            let desc = entry["description"].as_str().unwrap_or_default();
            let mode = match access_mode_label(&cmd) {
                "conditional" => "cond",
                "read_only" => "ro",
                _ => "rw",
            };
            let risk = entry["risk_policy"].as_str().unwrap_or("safe");
            let summary = match direct_tool_redirect(&cmd) {
                Some(direct) => format!("{desc} [{mode}/{risk}; direct:{direct}]"),
                None => format!("{desc} [{mode}/{risk}]"),
            };
            map.insert(cmd, Value::String(summary));
        }
        Value::Object(map)
    };
    Ok(json!({
        "count": count,
        "commands": commands,
        "excluded_for_security": [
            "auth.login_yggdrasil",
            "config.set_proxy_credentials",
            "content.set_curseforge_api_key"
        ],
        "note": "传入 command 获取完整 params_schema；传入 prefix 筛选单领域详情；标有 direct: 的指令直接调用对应一等工具。",
    }))
}

#[cfg(test)]
#[path = "launcher_schema_tests.rs"]
mod tests;
