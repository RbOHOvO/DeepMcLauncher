//! Forge / NeoForge 官方摘要验证预下载、后处理处理器调度与自定义 Java L3 审批门禁。

use std::collections::BTreeSet;
use std::path::PathBuf;

use ulid::Ulid;

use crate::commands::{check_cancel, Invocation};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::java::HostPlatform;
use crate::mc::loaders::installer_runner::{
    execute_installer_processors, prepare_installer_plan_with_options, InstallerPostProcessPlan,
};
use crate::mc::loaders::{fetch_official_installer_spec, verify_and_record_installer_archive};
use crate::mc::{AssetIndexJson, RuleContext, SharedPool, VersionJson};
use crate::types::{AssetKind, DownloadItem, InstanceConfig, JavaMode, LoaderLibrary, RiskLevel};

/// 在线取得官方摘要并验证或下载 Forge / NeoForge 安装器，同时返回经验证的内嵌配置。
pub(super) async fn fetch_verified_installer(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    pool: &SharedPool,
) -> DmcResult<Option<(PathBuf, Vec<u8>)>> {
    check_cancel(&ctx.cancel)?;
    let game = &instance.game;
    if active_mirrors_are_loopback_only(ctx) {
        return Ok(None);
    }

    let http = ctx.core().net_client().current_http();
    let spec = fetch_official_installer_spec(
        &http,
        game.loader,
        &game.mc_version,
        &game.loader_version,
        &ctx.cancel,
    )
    .await?
    .ok_or_else(|| DmcError::not_found("未在官方仓库找到对应的加载器安装器与可信摘要。"))?;

    let dest = pool.library_path(&spec.rel_path)?;
    if tokio::fs::metadata(&dest).await.is_ok_and(|m| m.is_file()) {
        match verify_and_record_installer_archive(
            pool.pool_root(),
            &spec.rel_path,
            &dest,
            &spec.hash,
        )
        .await
        {
            Ok(json) => return Ok(Some((dest, json))),
            Err(_) => {
                let _ = tokio::fs::remove_file(&dest).await;
            }
        }
    }

    check_cancel(&ctx.cancel)?;
    ctx.core()
        .downloader()
        .download_one_with_call_id(
            format!("loader_installer_{}", Ulid::new()),
            ctx.call_id_owned(),
            DownloadItem {
                url: spec.official_url,
                asset_kind: AssetKind::Library,
                dest_path: dest.clone(),
                hash: Some(spec.hash.clone()),
                expected_size: None,
                allow_mirrors: true,
            },
            ctx.cancel.clone(),
        )
        .await?;
    match verify_and_record_installer_archive(pool.pool_root(), &spec.rel_path, &dest, &spec.hash)
        .await
    {
        Ok(json) => Ok(Some((dest, json))),
        Err(err) => {
            let _ = tokio::fs::remove_file(&dest).await;
            Err(err)
        }
    }
}

/// 统一执行核心与加载器依赖下载 + Forge/NeoForge `install_profile.json` 处理器，
/// 在校验模式（`mc.verify_instance`）下全量核验处理器产物摘要，并在使用自定义 Java 时强制走 L3 审批。
#[allow(clippy::too_many_arguments)]
pub(in crate::commands) async fn download_core_and_run_processors(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    expected_instance_fp: &str,
    custom_java_preauthorized: bool,
    version: &VersionJson,
    pool: &SharedPool,
    extra_libs: Vec<LoaderLibrary>,
    asset_index: Option<AssetIndexJson>,
    installer_path: Option<PathBuf>,
    task_label: &str,
) -> DmcResult<(usize, u64)> {
    let verify_hashes = task_label == "mc.verify_instance";
    let data_root = ctx.core().paths()?.data_root.clone();
    let plan = build_postprocess_plan(
        installer_path,
        instance,
        version,
        pool,
        data_root,
        verify_hashes,
    )
    .await?;

    // 无远端 URL 的依赖由安装器解包或处理器生成，在后处理完成后核验。
    let (generated_libs, downloadable_libs): (Vec<_>, Vec<_>) =
        extra_libs.into_iter().partition(|lib| lib.url.is_none());
    let mut missing = pool
        .collect_missing_files_async(
            version.clone(),
            downloadable_libs,
            asset_index,
            RuleContext::for_platform(HostPlatform::current()),
            verify_hashes,
        )
        .await?;
    // 索引只能经由清单读取、校验和发布流程写入。
    missing.retain(|file| file.asset_kind != AssetKind::Manifest);

    if let Some(ref p) = plan {
        let mut seen: BTreeSet<PathBuf> = missing.iter().map(|i| i.dest_path.clone()).collect();
        for item in &p.download_items {
            if seen.insert(item.dest_path.clone()) {
                missing.push(item.clone());
            }
        }
    }

    let (mut downloaded_files, downloaded_bytes) = if missing.is_empty() {
        (0usize, 0u64)
    } else {
        let first = missing[0]
            .dest_path
            .strip_prefix(pool.pool_root())
            .unwrap_or(&missing[0].dest_path);
        let component = format!("{}（共 {} 个文件）", first.display(), missing.len());
        let report = super::mirror_select::repair_missing(
            ctx.core().mirrors(),
            &component,
            ctx.core().downloader().download_batch_with_call_id(
                format!("install_{}", Ulid::new()),
                task_label,
                Some(instance.id.clone()),
                ctx.call_id_owned(),
                missing,
                ctx.cancel.clone(),
            ),
        )
        .await?;
        (report.completed_files, report.total_bytes)
    };

    if let Some(ref p) = plan {
        if !p.steps.is_empty() {
            let java_path = pick_processor_java(
                ctx,
                instance,
                expected_instance_fp,
                custom_java_preauthorized,
                version,
            )
            .await?;
            execute_installer_processors(p, &java_path, &ctx.cancel).await?;
            if verify_hashes {
                downloaded_files = downloaded_files.saturating_add(p.steps.len());
            }
        }
    }

    if !generated_libs.is_empty() {
        let pool = pool.clone();
        tokio::task::spawn_blocking(move || {
            for lib in generated_libs {
                let path = pool.loader_library_path(&lib.path)?;
                if !pool.verify_file(&path, lib.size, lib.sha1.as_deref(), verify_hashes) {
                    return Err(DmcError::not_found(format!(
                        "缺少或损坏的加载器处理器产物：{}，请重新校验该版本。",
                        lib.name
                    )));
                }
            }
            Ok(())
        })
        .await
        .map_err(|err| DmcError::internal(format!("核验加载器产物失败：{err}")))??;
    }
    Ok((downloaded_files, downloaded_bytes))
}

async fn build_postprocess_plan(
    installer_path: Option<PathBuf>,
    instance: &InstanceConfig,
    version: &VersionJson,
    pool: &SharedPool,
    data_root: PathBuf,
    verify_hashes: bool,
) -> DmcResult<Option<InstallerPostProcessPlan>> {
    let Some(path) = installer_path else {
        return Ok(None);
    };
    let loader = instance.game.loader;
    let mc_version = instance.game.mc_version.clone();
    let loader_version = instance.game.loader_version.clone();
    let version = version.clone();
    let pool = pool.clone();
    let plan = tokio::task::spawn_blocking(move || {
        prepare_installer_plan_with_options(
            &path,
            loader,
            &mc_version,
            &loader_version,
            &version,
            &pool,
            &data_root,
            verify_hashes,
        )
    })
    .await
    .map_err(|err| DmcError::internal(format!("加载器处理器规划异常: {err}")))??;
    Ok((!plan.is_noop()).then_some(plan))
}

async fn pick_processor_java(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    expected_instance_fp: &str,
    custom_java_preauthorized: bool,
    version: &VersionJson,
) -> DmcResult<PathBuf> {
    if instance.runtime.java_mode == JavaMode::Custom {
        let raw_custom = instance.runtime.java_path.trim();
        if raw_custom.is_empty() {
            return Err(DmcError::invalid_params(
                "当前版本已启用自定义 Java 模式，但未配置有效的 Java 可执行文件路径。",
            ));
        }
        let custom_path = PathBuf::from(raw_custom);
        if !custom_java_preauthorized {
            let target = format!(
                "{} | java={} | config_sha256={}",
                instance.id, raw_custom, expected_instance_fp
            );
            ctx.authorize(
                RiskLevel::Critical,
                &target,
                "使用版本配置的自定义 Java 可执行文件运行模组加载器安装处理器。",
            )
            .await?;
        }
        // L3 审批通过后持锁复核实例配置指纹与自定义路径未发生并发修改（防止审批窗口 TOCTOU 调包）。
        {
            let _cfg_guard = ctx.lock_instance_config().await?;
            let (latest_cfg, latest_fp) = ctx
                .core()
                .load_instance_with_fingerprint_async(&instance.id)
                .await?;
            if latest_fp != expected_instance_fp
                || latest_cfg.runtime.java_mode != JavaMode::Custom
                || latest_cfg.runtime.java_path.trim() != raw_custom
            {
                return Err(DmcError::new(
                    ErrorCode::CloneBaseConflict,
                    "审批期间版本的自定义 Java 配置已变更，请重新发起。",
                ));
            }
        }
        let is_file = tokio::fs::metadata(&custom_path)
            .await
            .is_ok_and(|m| m.is_file());
        if !is_file {
            return Err(DmcError::not_found(format!(
                "自定义 Java 可执行文件不存在或无效：{}",
                custom_path.display()
            )));
        }
        return Ok(custom_path);
    }

    let installed = tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => return Err(crate::commands::cancelled()),
        res = ctx.core().probe_local_java() => res?,
    };
    let required = version.required_java_major();
    if let Ok(plan) = ctx.core().match_java_with_installed(
        &instance.game.mc_version,
        required,
        version.java_component(),
        &installed,
    ) {
        if let Some(rt) = plan.existing_match {
            return Ok(rt.path);
        }
    }
    if let Some(rt) = installed.iter().find(|rt| rt.major_version == required) {
        return Ok(rt.path.clone());
    }
    let min_major = if required >= 17 { 17 } else { 8 };
    if let Some(rt) = installed.iter().find(|rt| rt.major_version >= min_major) {
        return Ok(rt.path.clone());
    }
    if let Some(rt) = installed.first() {
        return Ok(rt.path.clone());
    }
    Err(DmcError::not_found(format!(
        "执行 {} 加载器安装处理器需要本机 Java {}（未检测到任何可用 Java 运行时）。",
        instance.game.loader, required
    ))
    .with_hint("请先在「设置 → Java 运行时」安装或扫描本地 Java 后重试。"))
}

fn active_mirrors_are_loopback_only(ctx: &Invocation<'_>) -> bool {
    let snaps = ctx.core().mirrors().active_snapshots();
    !snaps.is_empty()
        && snaps.iter().all(|s| {
            s.mirror
                .rewrite_url(crate::mc::NEOFORGE_MAVEN_BASE_URL, AssetKind::Library)
                .and_then(|u| url::Url::parse(&u).ok())
                .is_some_and(|parsed| {
                    matches!(
                        parsed.host_str(),
                        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
                    )
                })
        })
}
