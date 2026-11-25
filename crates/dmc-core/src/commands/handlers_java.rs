//! Java 动态匹配与安装（`java.match` / `java.install`）及独立启动脚本导出（`mc.export_script`）处理器。
//!
//! 严格遵循 INV-03 / INV-04 / INV-08：按版本清单动态推导至 `MC 26.1` / Java 25+，返回 Apple Silicon Rosetta 2 状态，
//! 脚本预览走 L1 脱敏返回，写宿主机脚本路径强制走 L3 桌面端 60s 审批防静默覆写。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use sysinfo::System;

use crate::commands::handlers_install::{
    load_or_download_version_json, resolve_loader_java, resolve_loader_patch,
};
use crate::commands::schema_gui::{
    ExportScriptParams, InstallJavaParams, MatchJavaParams, ScriptTarget,
};
use crate::commands::{cancelled, check_cancel, DispatchChannel, Invocation};
use crate::java::{
    adoptium_assets_api_url, detect_rosetta_status, install_java_archive_from_url,
    install_mojang_runtime_manifest, parse_mc_version_tuple, probe_java_binary,
    runtime_install_dir, AdoptiumAssetEntry, ArchiveFormat, HostOs, HostPlatform,
    MojangRuntimeCatalog, MojangRuntimeFileManifest, RosettaStatus, MOJANG_JAVA_RUNTIMES_URL,
};
use crate::mc::{
    build_launch_command, export_launch_script, write_launch_script_file, InstanceSubdirKind,
    LaunchBuildInput, ScriptPlatform, SharedPool, VersionJson,
};
use crate::net::{redact_url_userinfo, sanitize_reqwest_error, DEFAULT_REQUEST_TIMEOUT};
use crate::storage::locks::validate_version_segment;
use crate::types::{InstanceConfig, LaunchAuthTokens, RiskLevel, TargetArch};
use crate::{DmcError, DmcResult, ErrorCode};

/// 预览或导出脱敏独立启动脚本：`output_path: None` 走 L1 预览，传宿主机路径时强制经 L3 桌面审批防覆写。
pub(in crate::commands) async fn mc_export_script(
    ctx: Invocation<'_>,
    p: ExportScriptParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let instance = ctx.core().load_instance(&p.instance_id)?;
    let game_dir = ctx
        .core()
        .resolve_instance_subdir(&p.instance_id, InstanceSubdirKind::Root)?;
    let (platform, resolved_output) =
        resolve_script_target(&ctx, p.platform, p.output_path).await?;
    if let Some(ref out_path) = resolved_output {
        ctx.authorize(
            RiskLevel::Critical,
            &out_path.display().to_string(),
            "导出独立启动脚本到宿主机路径，可能覆盖同名文件。",
        )
        .await?;
    }

    validate_version_segment(&instance.game.mc_version)?;
    let pool = SharedPool::from_data_root(&ctx.core().paths()?.data_root);
    let version = load_or_download_version_json(&ctx, &pool, &instance.game.mc_version).await?;
    let (_, _, patch) = resolve_loader_patch(&ctx, &instance, &pool, &version).await?;
    let auth = resolve_script_auth(&ctx, &instance).await?;

    let target_os = match platform {
        ScriptPlatform::WindowsBat => HostOs::Windows,
        ScriptPlatform::PosixSh => match HostOs::current() {
            HostOs::Windows => HostOs::Linux,
            other => other,
        },
    };
    let java_path = resolve_loader_java(&ctx, &instance, &version)
        .await
        .unwrap_or_else(|| PathBuf::from(target_os.java_executable_name()));
    let mut sys = System::new();
    sys.refresh_memory();
    let mut spec = build_launch_command(&LaunchBuildInput {
        instance: &instance,
        game_dir: &game_dir,
        is_clone: false,
        java_path,
        pool: &pool,
        version: &version,
        loader_patch: patch.as_ref(),
        auth: &auth,
        host: HostPlatform::new(target_os, HostPlatform::current().arch),
        system_total_memory_mb: Some(sys.total_memory() / (1024 * 1024)),
        quick_play_override: None,
    })?;
    spec.working_dir = game_dir;

    let redactor = ctx.core().redactor().clone();
    let script = export_launch_script(&spec, platform, &redactor)?;
    if let Some(ref out_path) = resolved_output {
        let out_owned = out_path.clone();
        tokio::task::spawn_blocking(move || {
            write_launch_script_file(&out_owned, &spec, platform, &redactor)
        })
        .await
        .map_err(|err| DmcError::internal(format!("写入启动脚本任务失败: {err}")))??;
    }

    let platform_label = match platform {
        ScriptPlatform::PosixSh => "posix_sh",
        ScriptPlatform::WindowsBat => "windows_bat",
    };
    Ok(json!({
        "instance_id": instance.id,
        "platform": platform_label,
        "script": script,
        "output_path": resolved_output,
    }))
}

/// 探测本机与共享池 Java，按版本清单或默认规则匹配推荐运行时并返回 Apple Silicon Rosetta 2 状态。
pub(in crate::commands) async fn match_java(
    ctx: Invocation<'_>,
    p: MatchJavaParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    validate_version_segment(&p.mc_version)?;
    let (required_major, component) = resolve_java_spec(&ctx, &p.mc_version).await;
    let installed = tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => return Err(cancelled()),
        scan = ctx.core().probe_local_java() => scan?,
    };
    let plan = ctx.core().match_java_with_installed(
        &p.mc_version,
        required_major,
        component.as_deref(),
        &installed,
    )?;
    let (state, install_command) = match detect_rosetta_status(HostPlatform::current()) {
        RosettaStatus::NotApplicable => ("not_applicable", None),
        RosettaStatus::Installed => ("installed", None),
        RosettaStatus::Missing { install_command } => ("missing", Some(install_command)),
    };
    Ok(json!({
        "mc_version": p.mc_version,
        "plan": plan,
        "rosetta": { "state": state, "install_command": install_command },
        "installed_count": installed.len(),
    }))
}

/// 下载、哈希校验并原子解压受管 Java 运行时至 `<DataRoot>/pool/runtimes/`（优先 Mojang 清单，回退 Adoptium v3）。
pub(in crate::commands) async fn install_java(
    ctx: Invocation<'_>,
    p: InstallJavaParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    if !(1..=99).contains(&p.major_version) {
        return Err(DmcError::invalid_params(
            "major_version 必须在 1..=99 范围内。",
        ));
    }
    let host = HostPlatform::current();
    let target_arch = p.arch.unwrap_or(host.arch);
    let data_root = ctx.core().paths()?.data_root.clone();
    let http = ctx.core().net_client().current_http();

    let installed = match try_install_mojang_java(
        &ctx,
        &http,
        &data_root,
        host.os,
        target_arch,
        p.component.as_deref(),
        p.major_version,
    )
    .await
    {
        Ok(Some((java_path, install_dir))) => (java_path, install_dir, "mojang_runtime"),
        Err(err) if err.code == ErrorCode::Cancelled || p.component.is_some() => return Err(err),
        Ok(None) | Err(_) => {
            let (java_path, install_dir) = install_adoptium_java(
                &ctx,
                &http,
                &data_root,
                host.os,
                target_arch,
                p.major_version,
            )
            .await?;
            (java_path, install_dir, "adoptium_temurin")
        }
    };
    let probed = probe_java_binary(&installed.0, true).await.ok();
    Ok(json!({
        "java_path": installed.0,
        "install_dir": installed.1,
        "major_version": p.major_version,
        "arch": target_arch,
        "source": installed.2,
        "runtime": probed,
    }))
}

async fn resolve_script_target(
    ctx: &Invocation<'_>,
    explicit: Option<ScriptTarget>,
    output_path: Option<PathBuf>,
) -> DmcResult<(ScriptPlatform, Option<PathBuf>)> {
    let Some(path) = output_path else {
        let default_platform = match HostOs::current() {
            HostOs::Windows => ScriptPlatform::WindowsBat,
            HostOs::MacOs | HostOs::Linux => ScriptPlatform::PosixSh,
        };
        return Ok((
            explicit
                .map(ScriptPlatform::from)
                .unwrap_or(default_platform),
            None,
        ));
    };
    if !path.is_absolute() {
        return Err(DmcError::invalid_params("output_path 必须是绝对路径。"));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let inferred = match ext.as_str() {
        "sh" => ScriptPlatform::PosixSh,
        "bat" | "cmd" => ScriptPlatform::WindowsBat,
        _ => {
            return Err(DmcError::invalid_params(
                "output_path 后缀必须为 .sh、.bat 或 .cmd。",
            ))
        }
    };
    if let Some(target) = explicit.map(ScriptPlatform::from) {
        if target != inferred {
            return Err(DmcError::invalid_params(
                "platform 与 output_path 脚本后缀不匹配。",
            ));
        }
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| DmcError::invalid_params("output_path 缺少脚本文件名。"))?;
    let resolved = if ctx.dispatcher.channel == DispatchChannel::OfflineCli {
        path
    } else {
        let parent = path
            .parent()
            .ok_or_else(|| DmcError::invalid_params("output_path 缺少父目录。"))?;
        tokio::fs::canonicalize(parent).await?.join(file_name)
    };
    Ok((inferred, Some(resolved)))
}

async fn resolve_script_auth(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
) -> DmcResult<LaunchAuthTokens> {
    let has_account = !instance.account.override_account_id.trim().is_empty()
        || !ctx.core().config_snapshot().await.accounts.is_empty();
    if has_account {
        ctx.core()
            .prepare_launch_auth(&instance.id, None, ctx.cancel.child_token())
            .await
    } else {
        Ok(LaunchAuthTokens {
            username: "Player".to_owned(),
            uuid: "00000000000000000000000000000000".to_owned(),
            access_token: "0".to_owned(),
            user_type: "legacy".to_owned(),
            extra_jvm_args: Vec::new(),
        })
    }
}

async fn resolve_java_spec(ctx: &Invocation<'_>, mc_version: &str) -> (u32, Option<String>) {
    if let Ok(paths) = ctx.core().paths() {
        let json_path = SharedPool::from_data_root(&paths.data_root).version_json_path(mc_version);
        if let Ok(bytes) = tokio::fs::read(&json_path).await {
            if let Ok(ver) = serde_json::from_slice::<VersionJson>(&bytes) {
                return (
                    ver.required_java_major(),
                    ver.java_component().map(str::to_owned),
                );
            }
        }
    }
    let major = match parse_mc_version_tuple(mc_version) {
        Some((maj, min, _)) if (maj, min) >= (26, 1) => 25,
        Some((1, min, patch)) if (min, patch) >= (20, 5) => 21,
        Some((1, min, _)) if min >= 18 => 17,
        Some((1, 17, _)) => 16,
        _ => 8,
    };
    (major, None)
}

async fn try_install_mojang_java(
    ctx: &Invocation<'_>,
    http: &reqwest::Client,
    data_root: &Path,
    os: HostOs,
    arch: TargetArch,
    component: Option<&str>,
    major: u32,
) -> DmcResult<Option<(PathBuf, PathBuf)>> {
    let catalog_bytes = fetch_bytes(http, MOJANG_JAVA_RUNTIMES_URL, None, &ctx.cancel).await?;
    let catalog: MojangRuntimeCatalog = serde_json::from_slice(&catalog_bytes)?;
    let Some((comp_name, entry)) = catalog.resolve_entry(os, arch, component, major) else {
        return Ok(None);
    };
    let mf_bytes = fetch_bytes(
        http,
        &entry.manifest.url,
        Some(&entry.manifest.sha1),
        &ctx.cancel,
    )
    .await?;
    let manifest: MojangRuntimeFileManifest = serde_json::from_slice(&mf_bytes)?;
    let dest_dir = runtime_install_dir(data_root, comp_name, arch);
    let java_path =
        install_mojang_runtime_manifest(http, &manifest, &dest_dir, os, ctx.cancel.clone()).await?;
    Ok(Some((java_path, dest_dir)))
}

async fn install_adoptium_java(
    ctx: &Invocation<'_>,
    http: &reqwest::Client,
    data_root: &Path,
    os: HostOs,
    arch: TargetArch,
    major: u32,
) -> DmcResult<(PathBuf, PathBuf)> {
    let api_url = adoptium_assets_api_url(major, os, arch);
    let raw = fetch_bytes(http, &api_url, None, &ctx.cancel).await?;
    let assets: Vec<AdoptiumAssetEntry> = serde_json::from_slice(&raw)?;
    let pkg = &assets
        .first()
        .ok_or_else(|| {
            DmcError::not_found(format!("Adoptium 未找到 Java {major} ({arch:?}) 安装包。"))
        })?
        .binary
        .package;
    let format = if pkg.name.to_ascii_lowercase().ends_with(".zip") {
        ArchiveFormat::Zip
    } else {
        ArchiveFormat::TarGz
    };
    let dest_dir = runtime_install_dir(data_root, &format!("temurin-{major}"), arch);
    let java_path = install_java_archive_from_url(
        http,
        &pkg.link,
        Some(&pkg.checksum),
        format,
        &dest_dir,
        os,
        ctx.cancel.clone(),
    )
    .await?;
    Ok((java_path, dest_dir))
}

async fn fetch_bytes(
    http: &reqwest::Client,
    url: &str,
    expected_sha1: Option<&str>,
    cancel: &tokio_util::sync::CancellationToken,
) -> DmcResult<Vec<u8>> {
    let resp = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(cancelled()),
        res = http.get(url).timeout(DEFAULT_REQUEST_TIMEOUT).send() => {
            res.map_err(|e| sanitize_reqwest_error("拉取 Java 运行时元数据失败", &e))?
        }
    };
    if !resp.status().is_success() {
        return Err(DmcError::network(format!(
            "GET {} 返回 HTTP {}",
            redact_url_userinfo(url),
            resp.status().as_u16()
        )));
    }
    let bytes = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(cancelled()),
        res = resp.bytes() => {
            res.map_err(|e| sanitize_reqwest_error("读取 Java 运行时元数据失败", &e))?
        }
    };
    if let Some(exp) = expected_sha1 {
        let actual = hex::encode(Sha1::digest(&bytes));
        if !actual.eq_ignore_ascii_case(exp.trim()) {
            return Err(DmcError::hash_mismatch(
                "Java 运行时清单 SHA-1 校验不匹配。",
            ));
        }
    }
    Ok(bytes.to_vec())
}
