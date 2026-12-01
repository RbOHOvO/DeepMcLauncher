//! 根据可信实例目录与核心风险等级，为工作区及模组操作生成实际的审批决定。

use std::path::Path;

use dmc_core::mc::{clones::clone_root_for_instance, InstanceSubdirKind};
use dmc_core::security::{evaluate_risk, RiskTarget};
use dmc_core::{AppCore, DmcError, DmcResult, RiskLevel};
use serde_json::Value;

use super::{params::Target, policy::GateDecision};

pub(super) fn evaluate_sandbox_gate(
    core: &AppCore,
    cmd: &str,
    params: &Value,
    target: &Target,
) -> DmcResult<GateDecision> {
    let instance = target.instance.as_deref().ok_or_else(|| {
        DmcError::invalid_params("该沙盒指令必须指定有效的 instance_id 或 clone_id")
    })?;
    let root = match &target.clone {
        Some(id) => clone_root_for_instance(&core.paths()?.data_root, instance, id)?,
        None => core.resolve_instance_subdir(instance, InstanceSubdirKind::Root)?,
    };
    let rel_str = params
        .get("rel_path")
        .or_else(|| params.get("path"))
        .and_then(Value::as_str);
    let normalized = rel_str.map(|rel| rel.replace('\\', "/"));
    let relative = normalized.as_deref().map(Path::new);
    if matches!(cmd, "mod.toggle" | "mod.remove")
        && relative.is_some_and(|path| {
            path.strip_prefix("mods").ok().is_none_or(|rest| {
                rest.components().count() != 1 || rest.to_string_lossy().contains(['/', '\\'])
            })
        })
    {
        return Err(
            DmcError::sandbox_violation("模组路径必须位于 mods 目录下").with_hint(
                "请使用 mods/<文件名>.jar 格式（如 mods/example.jar），可直接复用 mod.list 返回的 rel_path。",
            ),
        );
    }
    let level = evaluate_risk(
        cmd,
        RiskTarget::Instance {
            root: &root,
            relative,
            is_clone: target.clone.is_some(),
        },
    )?;
    if level == RiskLevel::Critical {
        return Err(DmcError::sandbox_violation(
            "工作区工具禁止直接修改或删除正式存档文件，请使用专用存档指令。",
        ));
    }
    if target.clone.is_none()
        && matches!(cmd, "mod.remove" | "workspace.write" | "workspace.delete")
    {
        let risk_summary = match cmd {
            "mod.remove" => "移除正式版本模组（旧件移入回收区）",
            "workspace.delete" => "删除正式版本沙盒内文件",
            _ => "写入正式版本沙盒内文件",
        };
        return Ok(GateDecision::ConfirmL2 {
            tool_label: cmd.to_owned(),
            target_summary: rel_str.unwrap_or(instance).to_owned(),
            risk_summary: risk_summary.to_owned(),
            auto_edit_exempt: true,
        });
    }
    Ok(GateDecision::Allow)
}
