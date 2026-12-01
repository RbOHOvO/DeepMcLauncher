//! 本地模组、资源包与光影包显式路径导入处理器（`content.import_local`）。
//!
//! 严格遵循 `INV-03`（显式宿主机路径强制触发 L3 60s 审批）与 `INV-06`（委托 `AppCore::import_local_content_files`
//! 在单实例写锁内自动拍摄前置快照、移旧入回收区、校验原子重命名并递增 `mutation_rev`）。

use serde_json::Value;

use crate::error::{DmcError, DmcResult};
use crate::mc::InstanceSubdirKind;
use crate::security::{evaluate_risk, RiskTarget};
use crate::storage::validate_id;

use super::path_utils::expand_tilde;
use super::schema::result;
use super::schema_extra::ImportLocalContentParams;
use super::{check_cancel, Invocation};

/// 从显式宿主机路径导入本地 `.jar` 模组或 `.zip` 资源包/光影包（L3 极危审批保护）。
pub(super) async fn import_local_content(
    ctx: Invocation<'_>,
    p: ImportLocalContentParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    validate_id(&p.instance_id)?;
    if !matches!(
        p.kind,
        InstanceSubdirKind::Mods
            | InstanceSubdirKind::ResourcePacks
            | InstanceSubdirKind::ShaderPacks
    ) {
        return Err(DmcError::invalid_params(
            "仅支持导入到 mods、resource_packs 或 shader_packs 目录。",
        ));
    }
    if p.paths.is_empty() {
        return Err(DmcError::invalid_params("至少需要提供一个本地文件路径。"));
    }

    let mut expanded = Vec::with_capacity(p.paths.len());
    for raw in &p.paths {
        if raw.as_os_str().is_empty() {
            return Err(DmcError::invalid_params("文件路径不能为空。"));
        }
        let path = expand_tilde(raw)?;
        if !path.is_absolute() {
            return Err(DmcError::invalid_params(
                "本地导入源路径必须是绝对路径（支持 ~/ 开头）。",
            ));
        }
        expanded.push(path);
    }

    let risk = evaluate_risk("content.import_local", RiskTarget::HostPath(&expanded[0]))?;
    let preview = expanded
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let kind = serde_json::to_value(p.kind)?;
    let target_summary = format!(
        "{} / {} ← {}",
        p.instance_id,
        kind.as_str().unwrap_or(""),
        preview
    );
    ctx.authorize(
        risk,
        &target_summary,
        "从宿主机读取本地内容文件并导入至正式版本目录，同名旧文件会先快照并移入回收区。",
    )
    .await?;
    check_cancel(&ctx.cancel)?;

    let report = ctx
        .core()
        .import_local_content_files(&p.instance_id, p.kind, &expanded)
        .await?;
    result(report)
}
