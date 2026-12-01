//! 本地整合包（Modrinth / CurseForge / MCBBS / MultiMC）导入处理器。
//!
//! 严格遵循 INV-03（普通导入与原生拖放导入均经 `RiskTarget::HostPath` 走桌面 L3 60s 审批）、
//! 防 Zip Slip / 防解压炸弹解包、多源并发下载校验与失败回滚错误上报及待清理标记。

#[path = "handlers_import_cf.rs"]
mod cf_ops;

use std::path::{Path, PathBuf};

use chrono::Utc;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use ulid::Ulid;
use uuid::Uuid;

use crate::commands::path_utils::expand_tilde;
use crate::commands::schema::result;
use crate::commands::schema_gui::{ImportModpackParams, InstallInstanceParams};
use crate::commands::{check_cancel, DispatchChannel, Invocation};
use crate::content::mods::hash_mod_stream;
use crate::content::search::public_mod_url;
use crate::error::{DmcError, DmcResult};
use crate::mc::modpack::{
    extract_modpack_overrides, parse_modpack_archive, ModpackImportReport, ModpackRemoteFile,
    ParsedModpack,
};
use crate::net::downloader::DownloadPlan;
use crate::security::{evaluate_risk, RiskTarget};
use crate::storage::dir_handle::BoundDir;
use crate::types::{AssetKind, DownloadItem, GameSpec, HashSpec, InstanceConfig};
use crate::AppCore;

use cf_ops::resolve_curseforge_pack_files;

/// 从宿主机整合包归档创建全新独立版本、解包覆盖目录、下载校验远端模组并补齐游戏核心。
pub(in crate::commands) async fn import_instance(
    ctx: Invocation<'_>,
    mut p: ImportModpackParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    if p.archive_path.as_os_str().is_empty() {
        return Err(DmcError::invalid_params("archive_path 不能为空。"));
    }
    p.archive_path = expand_tilde(&p.archive_path)?;
    let risk = evaluate_risk("instance.import", RiskTarget::HostPath(&p.archive_path))?;
    let target_label = p.archive_path.to_string_lossy().into_owned();
    ctx.authorize(
        risk,
        &target_label,
        "读取本地整合包文件并创建全新独立版本，不会改动现有版本与存档。",
    )
    .await?;
    let report = import_instance_authorized(ctx, p).await?;
    result(report)
}

impl crate::commands::CommandDispatcher {
    /// 仅供桌面宿主在核验操作系统原生拖放票据后调用，仍强制触发桌面 L3 60 秒红框确认（INV-03）。
    pub async fn import_os_dropped_modpack(
        &self,
        archive_path: PathBuf,
        name: Option<String>,
        install_core: bool,
        cancel: CancellationToken,
    ) -> DmcResult<ModpackImportReport> {
        self.import_os_dropped_modpack_with_call_id(archive_path, name, install_core, cancel, None)
            .await
    }

    /// 仅供桌面宿主在核验操作系统原生拖放票据后调用（支持透传 `call_id` 精确取消），统一走标准 L3 60s 审批。
    pub async fn import_os_dropped_modpack_with_call_id(
        &self,
        archive_path: PathBuf,
        name: Option<String>,
        install_core: bool,
        cancel: CancellationToken,
        call_id: Option<&str>,
    ) -> DmcResult<ModpackImportReport> {
        let display = archive_path.clone();
        self.import_os_dropped_modpack_with_display(
            archive_path,
            &display,
            name,
            install_core,
            cancel,
            call_id,
        )
        .await
    }

    /// 仅供桌面宿主在核验并暂存操作系统拖放票据后调用：L3 弹窗展示用户原始拖放路径 `display_path`，解包读取已验真暂存副本 `archive_path`。
    pub async fn import_os_dropped_modpack_with_display(
        &self,
        archive_path: PathBuf,
        display_path: &Path,
        name: Option<String>,
        install_core: bool,
        cancel: CancellationToken,
        call_id: Option<&str>,
    ) -> DmcResult<ModpackImportReport> {
        if self.channel != DispatchChannel::DesktopUi {
            return Err(DmcError::approval_denied(
                "仅桌面窗口原生拖放通道可调用整合包拖放导入。",
            ));
        }
        if archive_path.as_os_str().is_empty() || display_path.as_os_str().is_empty() {
            return Err(DmcError::invalid_params("archive_path 不能为空。"));
        }
        let expanded = expand_tilde(&archive_path)?;
        let dummy_req = crate::CallRequest {
            command: "instance.import".into(),
            params: Value::Null,
            confirm_token: None,
        };
        let normalized_call_id = call_id.map(str::trim).filter(|id| !id.is_empty());
        let ctx = Invocation {
            dispatcher: self,
            request: &dummy_req,
            cancel,
            confirmed: false,
            session_id: None,
            call_id: normalized_call_id,
        };
        let run = async {
            let risk = evaluate_risk("instance.import", RiskTarget::HostPath(display_path))?;
            let target_label = display_path.to_string_lossy().into_owned();
            ctx.authorize(
                risk,
                &target_label,
                "读取本地整合包文件并创建全新独立版本，不会改动现有版本与存档。",
            )
            .await?;
            import_instance_authorized(
                ctx,
                ImportModpackParams {
                    archive_path: expanded,
                    name,
                    install_core,
                },
            )
            .await
        };
        match run.await {
            Ok(report) => Ok(report),
            Err(mut err) => {
                err.message = self.redact(&err.message);
                err.hint = err.hint.map(|h| self.redact(&h));
                Err(err)
            }
        }
    }
}

/// 在已完成授权（如桌面 L3 审批或受控远端市场整合包临时下载）后执行完整整合包导入事务。
pub(in crate::commands) async fn import_instance_authorized(
    ctx: Invocation<'_>,
    p: ImportModpackParams,
) -> DmcResult<ModpackImportReport> {
    check_cancel(&ctx.cancel)?;

    let archive_path = p.archive_path.clone();
    let parsed = tokio::task::spawn_blocking(move || parse_modpack_archive(&archive_path))
        .await
        .map_err(|err| DmcError::internal(format!("整合包解析任务异常：{err}")))??;

    let display_name = p
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| parsed.preview.name.clone());

    let instance_id = format!("mc_{}", Uuid::new_v4());
    let config = InstanceConfig::new(
        instance_id.clone(),
        display_name.clone(),
        Utc::now().to_rfc3339(),
        GameSpec {
            mc_version: parsed.preview.mc_version.clone(),
            loader: parsed.preview.loader,
            loader_version: parsed.preview.loader_version.clone(),
        },
    );
    config.validate()?;

    let identity = {
        let _config_guard = ctx.lock_instance_config().await?;
        ctx.core().create_instance_for_import(&config).await?
    };

    let core_cleanup = ctx.core().clone();
    let import_result: DmcResult<ModpackImportReport> = async {
        let _install_guard = ctx.core().begin_instance_install(&instance_id)?;
        run_import_steps(ctx, &p, &instance_id, &display_name, parsed).await
    }
    .await;
    match import_result {
        Ok(report) => Ok(report),
        Err(err) => Err(rollback_failed_import(&core_cleanup, &instance_id, identity, err).await),
    }
}

/// 导入或外部版本迁移中途失败时回滚删除新建的半成品版本；若清理本身失败，保留原始错误并附带清理错误与残留 `instance_id` 及待清理登记。
pub(in crate::commands) async fn rollback_failed_import(
    core: &AppCore,
    instance_id: &str,
    identity: crate::storage::instances::InstanceIdentity,
    mut err: DmcError,
) -> DmcError {
    if let Err(cleanup_err) = core.cleanup_failed_import(instance_id, identity).await {
        err.message = format!(
            "{}（清理残留半成品版本 {instance_id} 失败：{}）",
            err.message, cleanup_err.message
        );
        let extra_hint =
            format!("请核实版本 {instance_id} 的运行状态；仅已隔离的残留目录可在重启后自动清理。");
        err.hint = Some(match err.hint.take() {
            Some(existing) if !existing.is_empty() => format!("{existing} {extra_hint}"),
            _ => extra_hint,
        });
    }
    err
}

async fn run_import_steps(
    ctx: Invocation<'_>,
    p: &ImportModpackParams,
    instance_id: &str,
    display_name: &str,
    parsed: ParsedModpack,
) -> DmcResult<ModpackImportReport> {
    check_cancel(&ctx.cancel)?;
    let core = ctx.core().clone();
    let instance_root = core.instance_dir(instance_id)?;

    let archive_for_extract = p.archive_path.clone();
    let prefixes = parsed.override_prefixes;
    let root_for_extract = instance_root.clone();
    let extracted_files = tokio::task::spawn_blocking(move || {
        extract_modpack_overrides(&archive_for_extract, &prefixes, &root_for_extract)
    })
    .await
    .map_err(|err| DmcError::internal(format!("整合包解包任务异常：{err}")))??;
    check_cancel(&ctx.cancel)?;

    let (mut remote_files, mut skipped_curseforge_files) =
        (parsed.remote_files, parsed.preview.skipped_curseforge_files);
    if parsed.preview.format == crate::mc::modpack::ModpackFormat::Curseforge
        && skipped_curseforge_files > 0
    {
        if let Some(cf_client) = ctx.core().curseforge_client()? {
            let (cf_files, cf_skipped) = resolve_curseforge_pack_files(
                &cf_client,
                &p.archive_path,
                &parsed.root_prefix,
                ctx.cancel.clone(),
            )
            .await?;
            remote_files.extend(cf_files);
            skipped_curseforge_files = cf_skipped;
        }
    }
    let downloaded_pack_files =
        download_pack_files(&ctx, instance_id, &instance_root, remote_files).await?;
    check_cancel(&ctx.cancel)?;

    let (downloaded_core_files, required_java_major) = if p.install_core {
        let core_val = super::mc_install_instance_inner(
            ctx,
            InstallInstanceParams {
                instance_id: instance_id.to_owned(),
                download_assets: true,
            },
        )
        .await?;
        let files = core_val["downloaded_files"].as_u64().unwrap_or(0) as usize;
        let java = core_val["required_java_major"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok());
        (files, java)
    } else {
        (0, None)
    };

    core.meta_cache().invalidate_inspection(instance_id);
    Ok(ModpackImportReport {
        instance_id: instance_id.to_owned(),
        name: display_name.to_owned(),
        format: parsed.preview.format,
        mc_version: parsed.preview.mc_version,
        loader: parsed.preview.loader,
        loader_version: parsed.preview.loader_version,
        extracted_files,
        downloaded_pack_files,
        downloaded_core_files,
        skipped_curseforge_files,
        required_java_major,
    })
}

async fn download_pack_files(
    ctx: &Invocation<'_>,
    instance_id: &str,
    instance_root: &Path,
    mut files: Vec<ModpackRemoteFile>,
) -> DmcResult<usize> {
    if files.is_empty() {
        return Ok(0);
    }
    let mut items = Vec::with_capacity(files.len());
    for entry in &mut files {
        let (first, fallbacks) = entry
            .urls
            .split_first()
            .ok_or_else(|| DmcError::invalid_params("整合包缺少下载地址。"))?;
        items.push(DownloadPlan {
            item: DownloadItem {
                url: first.clone(),
                asset_kind: AssetKind::Mod,
                dest_path: instance_root.join(&entry.rel_path),
                hash: entry.sha1.take().map(HashSpec::Sha1),
                expected_size: entry.file_size,
                allow_mirrors: false,
            },
            fallback_urls: fallbacks.to_vec(),
            sha512: entry.sha512.take(),
        });
    }
    let report = ctx
        .core()
        .downloader()
        .download_plans(
            format!("modpack_{}", Ulid::new()),
            "instance.import".into(),
            Some(instance_id.to_owned()),
            ctx.call_id_owned(),
            items,
            ctx.cancel.clone(),
        )
        .await?;

    let Some(db) = ctx.core().db_opt().cloned() else {
        return Ok(report.completed_files);
    };
    let root = instance_root.to_owned();
    tokio::task::spawn_blocking(move || -> DmcResult<()> {
        let root = BoundDir::open(&root)?;
        for entry in files.iter().filter(|e| e.rel_path.starts_with("mods/")) {
            let Some(url) = entry.urls.iter().find(|u| public_mod_url(u)) else {
                continue;
            };
            let (file, _) = root
                .target(Path::new(&entry.rel_path), false)?
                .open()?
                .ok_or_else(|| {
                    DmcError::not_found("Downloaded mod disappeared before source registration")
                })?;
            let (sha256, _) = hash_mod_stream(file, |_| {})?;
            let _ = db.set_with_ttl(&format!("mod_source:{sha256}"), url, None);
        }
        Ok(())
    })
    .await
    .map_err(|err| DmcError::internal(format!("整合包文件校验任务异常：{err}")))??;

    Ok(report.completed_files)
}
