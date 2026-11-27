//! 本地整合包（Modrinth / CurseForge / MCBBS / MultiMC）导入处理器。
//!
//! 严格遵循 INV-03（显式宿主机路径经 `RiskTarget::HostPath` 走桌面 L3 60s 审批）、
//! 防 Zip Slip / 防解压炸弹解包、多源并发下载校验与失败自动回滚清理半残实例目录。

use std::fs::File;
use std::path::Path;

use chrono::Utc;
use serde_json::Value;
use sha2::{Digest, Sha512};
use ulid::Ulid;
use uuid::Uuid;

use crate::commands::schema::result;
use crate::commands::schema_gui::{ImportModpackParams, InstallInstanceParams};
use crate::commands::{check_cancel, Invocation};
use crate::content::mods::hash_mod_stream;
use crate::content::search::public_mod_url;
use crate::error::{DmcError, DmcResult};
use crate::mc::modpack::{
    extract_modpack_overrides, parse_modpack_archive, ModpackImportReport, ModpackRemoteFile,
    ParsedModpack,
};
use crate::security::{evaluate_risk, RiskTarget};
use crate::types::{AssetKind, DownloadItem, GameSpec, HashSpec, InstanceConfig};

/// 从宿主机整合包归档创建全新独立版本、解包覆盖目录、下载校验远端模组并补齐游戏核心。
pub(in crate::commands) async fn import_instance(
    ctx: Invocation<'_>,
    p: ImportModpackParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    if p.archive_path.as_os_str().is_empty() {
        return Err(DmcError::invalid_params("archive_path 不能为空。"));
    }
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
    /// 仅供桌面宿主在核验操作系统原生拖放路径后调用，绝不经由 HTTP/CLI/AI 命令派发暴露。
    pub async fn import_os_dropped_modpack(
        &self,
        archive_path: std::path::PathBuf,
        name: Option<String>,
        install_core: bool,
        cancel: tokio_util::sync::CancellationToken,
    ) -> DmcResult<ModpackImportReport> {
        if self.channel != crate::commands::DispatchChannel::DesktopUi {
            return Err(DmcError::approval_denied(
                "仅桌面窗口原生拖放通道可免弹窗导入整合包。",
            ));
        }
        let dummy_req = crate::CallRequest {
            command: "instance.import".into(),
            params: Value::Null,
            confirm_token: None,
        };
        let ctx = Invocation {
            dispatcher: self,
            request: &dummy_req,
            cancel,
            confirmed: false,
            session_id: None,
        };
        import_instance_authorized(
            ctx,
            ImportModpackParams {
                archive_path,
                name,
                install_core,
            },
        )
        .await
    }
}

/// 在已完成授权（桌面 L3 审批或操作系统原生拖放核验）后执行完整整合包导入事务。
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

    {
        let _config_guard = ctx.lock_instance_config().await?;
        ctx.core().create_instance(&config).await?;
    }

    let core_cleanup = ctx.core().clone();
    let import_result = run_import_steps(ctx, &p, &instance_id, &display_name, &parsed).await;
    match import_result {
        Ok(report) => Ok(report),
        Err(err) => {
            // 导入失败或中途取消时清理本次新建的半残实例，不污染版本列表。
            let _ = core_cleanup
                .delete_instance_after_approval(&instance_id)
                .await;
            Err(err)
        }
    }
}

async fn run_import_steps(
    ctx: Invocation<'_>,
    p: &ImportModpackParams,
    instance_id: &str,
    display_name: &str,
    parsed: &ParsedModpack,
) -> DmcResult<ModpackImportReport> {
    check_cancel(&ctx.cancel)?;
    let core = ctx.core().clone();
    let instance_root = core.instance_dir(instance_id)?;

    // 1. 先安全解包 overrides / client-overrides（按覆盖优先级顺序写入）。
    let archive_for_extract = p.archive_path.clone();
    let prefixes = parsed.override_prefixes.clone();
    let root_for_extract = instance_root.clone();
    let extracted_files = tokio::task::spawn_blocking(move || {
        extract_modpack_overrides(&archive_for_extract, &prefixes, &root_for_extract)
    })
    .await
    .map_err(|err| DmcError::internal(format!("整合包解包任务异常：{err}")))??;
    check_cancel(&ctx.cancel)?;

    // 2. 并发下载整合包声明的远端文件（如 Modrinth .mrpack 的模组与资源）并核验哈希。
    let downloaded_pack_files =
        download_pack_files(&ctx, &instance_root, &parsed.remote_files).await?;
    check_cancel(&ctx.cancel)?;

    // 3. 补齐游戏客户端、加载器与资源索引至共享池，导入完成后即可直接启动。
    let (downloaded_core_files, required_java_major) = if p.install_core {
        let core_val = super::mc_install_instance(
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
        mc_version: parsed.preview.mc_version.clone(),
        loader: parsed.preview.loader,
        loader_version: parsed.preview.loader_version.clone(),
        extracted_files,
        downloaded_pack_files,
        downloaded_core_files,
        skipped_curseforge_files: parsed.preview.skipped_curseforge_files,
        required_java_major,
    })
}

async fn download_pack_files(
    ctx: &Invocation<'_>,
    instance_root: &Path,
    files: &[ModpackRemoteFile],
) -> DmcResult<usize> {
    if files.is_empty() {
        return Ok(0);
    }
    let mut items = Vec::with_capacity(files.len());
    for entry in files {
        let dest = instance_root.join(&entry.rel_path);
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        items.push(DownloadItem {
            url: entry.urls[0].clone(),
            asset_kind: AssetKind::Mod,
            dest_path: dest,
            hash: entry.sha1.clone().map(HashSpec::Sha1),
            expected_size: entry.file_size,
            allow_mirrors: false,
        });
    }
    let report = ctx
        .core()
        .downloader()
        .download_batch(
            format!("modpack_{}", Ulid::new()),
            "instance.import",
            items,
            ctx.cancel.clone(),
        )
        .await?;

    // 额外校验 SHA-512（若声明）并登记 mods/ 来源以支持后续快照溯源与回收区保护。
    let db = ctx.core().db_opt().cloned();
    let root = instance_root.to_owned();
    let files_owned = files.to_vec();
    tokio::task::spawn_blocking(move || -> DmcResult<()> {
        for entry in &files_owned {
            let dest = root.join(&entry.rel_path);
            let mut file = File::open(&dest)?;
            let mut sha512 = Sha512::new();
            let (sha256, _) = hash_mod_stream(&mut file, |chunk| sha512.update(chunk))?;
            if let Some(expected) = &entry.sha512 {
                let actual = hex::encode(sha512.finalize());
                if !actual.eq_ignore_ascii_case(expected) {
                    let _ = std::fs::remove_file(&dest);
                    return Err(DmcError::hash_mismatch(format!(
                        "整合包文件 {} SHA-512 校验失败。",
                        entry.rel_path
                    )));
                }
            }
            if entry.rel_path.starts_with("mods/") {
                if let (Some(db), Some(url)) = (db.as_deref(), entry.urls.first()) {
                    if public_mod_url(url) {
                        let _ = db.set_with_ttl(&format!("mod_source:{sha256}"), url, None);
                    }
                }
            }
        }
        Ok(())
    })
    .await
    .map_err(|err| DmcError::internal(format!("整合包文件校验任务异常：{err}")))??;

    Ok(report.completed_files)
}
