//! 外部 `.minecraft` 目录扫描（`instance.scan_external_mc`）与版本迁移（`instance.import_external_mc`）处理器。
//!
//! 严格遵循 `INV-02` / `INV-03`：扫描与迁移宿主机 `.minecraft` 目录均强制触发桌面 L3 60 秒审批，
//! 支持 `"__default__"` 跨平台默认目录及 `%APPDATA%` / `%USERPROFILE%` / `~` 展开，失败回滚保留清理详情与待清理标记。

use chrono::Utc;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::error::{DmcError, DmcResult};
use crate::mc::external_import::{
    copy_external_version_contents_with_call_id, scan_external_minecraft_dir,
};
use crate::security::{evaluate_risk, RiskTarget};
use crate::storage::locks::validate_version_segment;
use crate::types::{GameSpec, InstanceConfig};

use super::handlers_install::{mc_install_instance_with_label, rollback_failed_import};
use super::path_utils::resolve_external_mc_dir;
use super::schema_extra::{ImportExternalMcParams, ScanExternalMcParams};
use super::schema_gui::InstallInstanceParams;
use super::{check_cancel, Invocation};

/// 扫描外部 `.minecraft` 目录或单个版本目录，返回可迁移版本摘要列表（受 L3 `HostPath` 审批保护）。
pub(super) async fn scan_external_mc(
    ctx: Invocation<'_>,
    p: ScanExternalMcParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    if p.mc_dir.as_os_str().is_empty() {
        return Err(DmcError::invalid_params("mc_dir 不能为空。"));
    }
    let expanded = resolve_external_mc_dir(&p.mc_dir)?;
    if !expanded.is_absolute() {
        return Err(DmcError::invalid_params(
            "mc_dir 必须是绝对目录路径（支持 ~/、%APPDATA% 或 __default__）。",
        ));
    }
    let risk = evaluate_risk("instance.scan_external_mc", RiskTarget::HostPath(&expanded))?;
    ctx.authorize(
        risk,
        &expanded.display().to_string(),
        "扫描宿主机外部 .minecraft 目录中的已有版本清单，不会改动源目录文件。",
    )
    .await?;
    check_cancel(&ctx.cancel)?;

    let scan_path = expanded.clone();
    let versions = tokio::task::spawn_blocking(move || scan_external_minecraft_dir(&scan_path))
        .await
        .map_err(|err| DmcError::internal(format!("扫描外部 .minecraft 目录任务异常：{err}")))??;

    Ok(json!({
        "mc_dir": expanded,
        "versions": versions,
    }))
}

/// 从外部 `.minecraft` 迁移指定版本并新建独立版本（L3 极危审批保护）。
pub(super) async fn import_external_mc(
    ctx: Invocation<'_>,
    p: ImportExternalMcParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    if p.mc_dir.as_os_str().is_empty() || p.version_id.trim().is_empty() {
        return Err(DmcError::invalid_params("mc_dir 与 version_id 不能为空。"));
    }
    let expanded = resolve_external_mc_dir(&p.mc_dir)?;
    if !expanded.is_absolute() {
        return Err(DmcError::invalid_params(
            "mc_dir 必须是绝对目录路径（支持 ~/、%APPDATA% 或 __default__）。",
        ));
    }
    let version_id = p.version_id.trim().to_owned();
    let risk = evaluate_risk(
        "instance.import_external_mc",
        RiskTarget::HostPath(&expanded),
    )?;
    let target_label = format!("{} [{}]", expanded.display(), version_id);
    ctx.authorize(
        risk,
        &target_label,
        "从外部 .minecraft 目录迁移指定版本并创建独立版本，不会改动源目录文件。",
    )
    .await?;
    check_cancel(&ctx.cancel)?;

    let scan_path = expanded.clone();
    let versions = tokio::task::spawn_blocking(move || scan_external_minecraft_dir(&scan_path))
        .await
        .map_err(|err| DmcError::internal(format!("扫描外部版本任务异常：{err}")))??;
    let entry = versions
        .into_iter()
        .find(|v| v.version_id == version_id)
        .ok_or_else(|| DmcError::not_found(format!("在外部目录中未找到版本「{version_id}」。")))?;

    validate_version_segment(&entry.mc_version)?;
    if !entry.loader_version.is_empty() {
        validate_version_segment(&entry.loader_version)?;
    }

    let display_name = p
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| entry.version_id.clone());

    let instance_id = format!("mc_{}", Uuid::new_v4());
    let config = InstanceConfig::new(
        instance_id.clone(),
        display_name.clone(),
        Utc::now().to_rfc3339(),
        GameSpec {
            mc_version: entry.mc_version.clone(),
            loader: entry.loader,
            loader_version: entry.loader_version.clone(),
        },
    );
    config.validate()?;
    check_cancel(&ctx.cancel)?;
    let identity = {
        let _config_guard = ctx.lock_instance_config().await?;
        ctx.core().create_instance_for_import(&config).await?
    };

    let core_cleanup = ctx.core().clone();
    let import_res: DmcResult<(usize, usize)> = async {
        let _install_guard = ctx.core().begin_instance_install(&instance_id)?;
        let instance_root = ctx.core().instance_dir(&instance_id)?;
        let events = ctx.core().events().clone();
        let cancel = ctx.cancel.clone();
        let call_id = ctx.call_id_owned();
        let mc_root = expanded.clone();
        let ver_id = entry.version_id.clone();
        let include_saves = p.include_saves;
        let copied_files = tokio::task::spawn_blocking(move || {
            copy_external_version_contents_with_call_id(
                &mc_root,
                &ver_id,
                &instance_root,
                include_saves,
                call_id.as_deref(),
                Some(&events),
                &cancel,
            )
        })
        .await
        .map_err(|err| DmcError::internal(format!("外部版本文件复制任务异常：{err}")))??;
        check_cancel(&ctx.cancel)?;

        let downloaded_core_files = if p.install_core {
            let core_summary = mc_install_instance_with_label(
                ctx,
                InstallInstanceParams {
                    instance_id: instance_id.clone(),
                    download_assets: true,
                },
                "instance.import_external_mc",
            )
            .await?;
            core_summary["downloaded_files"].as_u64().unwrap_or(0) as usize
        } else {
            0
        };
        Ok((copied_files, downloaded_core_files))
    }
    .await;

    match import_res {
        Ok((copied_files, downloaded_core_files)) => {
            core_cleanup
                .meta_cache()
                .invalidate_inspection(&instance_id);
            Ok(json!({
                "instance_id": instance_id,
                "name": display_name,
                "mc_version": entry.mc_version,
                "loader": entry.loader,
                "loader_version": entry.loader_version,
                "copied_files": copied_files,
                "downloaded_core_files": downloaded_core_files,
            }))
        }
        Err(err) => Err(rollback_failed_import(&core_cleanup, &instance_id, identity, err).await),
    }
}
