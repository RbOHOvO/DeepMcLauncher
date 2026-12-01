//! 正式实例一键导出整合包（`.mrpack` / MCBBS `.zip`）指令处理器。
//!
//! 严格守住 `INV-03`：写入宿主机路径前强制规范化父目录并触发 L3 极危 60 秒红框审批。

use serde_json::Value;

use crate::commands::path_utils::expand_tilde;
use crate::error::{DmcError, DmcResult};
use crate::mc::modpack::{
    export_instance_modpack_with_call_id, ModpackExportFormat, ModpackExportOptions,
};
use crate::mc::InstanceSubdirKind;
use crate::storage::validate_id;
use crate::RiskLevel;

use super::super::schema::result;
use super::super::schema_gui::ExportModpackParams;
use super::super::{check_cancel, Invocation};

/// 导出实例为 `.mrpack` 或 MCBBS/PCL `.zip` 整合包（L3 审批保护）。
pub(in crate::commands) async fn export_instance(
    ctx: Invocation<'_>,
    p: ExportModpackParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    validate_id(&p.instance_id)?;
    let expanded = expand_tilde(&p.output_path)?;
    let expected_ext = p.format.extension();
    if !expanded.is_absolute()
        || !expanded
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(expected_ext))
    {
        return Err(DmcError::invalid_params(format!(
            "导出路径必须为绝对路径且以 .{expected_ext} 结尾。"
        )));
    }
    let file_name = expanded
        .file_name()
        .ok_or_else(|| DmcError::invalid_params("导出路径缺少文件名。"))?;

    ctx.dispatcher.require_approval_channel()?;
    let instance = ctx.core().load_instance_async(&p.instance_id).await?;
    let instance_root = ctx
        .core()
        .resolve_instance_subdir_async(&p.instance_id, InstanceSubdirKind::Root)
        .await?;

    let output = {
        let parent = expanded
            .parent()
            .ok_or_else(|| DmcError::invalid_params("导出路径缺少父目录。"))?;
        tokio::fs::canonicalize(parent)
            .await
            .map_err(|_| DmcError::not_found("导出目标文件夹不存在，请确认目录路径。"))?
            .join(file_name)
    };

    let fmt_label = match p.format {
        ModpackExportFormat::Mrpack => "Modrinth 整合包 (.mrpack)",
        ModpackExportFormat::Zip => "MCBBS / PCL 整合包 (.zip)",
    };
    ctx.authorize(
        RiskLevel::Critical,
        &output.display().to_string(),
        &format!(
            "导出「{}」为 {fmt_label}，可能覆盖同名文件。",
            instance.name
        ),
    )
    .await?;
    check_cancel(&ctx.cancel)?;

    let opts = ModpackExportOptions {
        format: p.format,
        name: p
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&instance.name)
            .to_owned(),
        version: p
            .version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("1.0.0")
            .to_owned(),
        summary: p.summary.unwrap_or_default().trim().to_owned(),
        author: p.author.unwrap_or_default().trim().to_owned(),
        include_resourcepacks: p.include_resourcepacks,
        include_shaderpacks: p.include_shaderpacks,
        include_options: p.include_options,
        include_saves: p.include_saves,
    };

    let events = ctx.core().events().clone();
    let cancel = ctx.cancel.clone();
    let call_id = ctx.call_id_owned();
    let report = tokio::task::spawn_blocking(move || {
        export_instance_modpack_with_call_id(
            &instance,
            &instance_root,
            &output,
            &opts,
            call_id.as_deref(),
            Some(&events),
            &cancel,
        )
    })
    .await
    .map_err(|err| DmcError::internal(format!("整合包导出任务异常退出：{err}")))??;

    result(report)
}
