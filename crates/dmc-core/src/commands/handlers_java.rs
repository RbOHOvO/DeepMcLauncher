//! Java 动态匹配与安装（`java.match` / `java.install`）及独立启动脚本导出（`mc.export_script`）处理器。
//!
//! 严格遵循 INV-03 / INV-04 / INV-08：按版本清单动态推导至 `MC 26.1` / Java 25+，返回 Apple Silicon Rosetta 2 状态，
//! 脚本预览走 L1 脱敏返回，写宿主机脚本路径强制走 L3 桌面端 60s 审批防静默覆写。

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::commands::handlers_install::{load_or_download_version_json, resolve_loader_patch};
use crate::commands::schema_gui::{ExportScriptParams, MatchJavaParams, ScriptTarget};
use crate::commands::{cancelled, check_cancel, DispatchChannel, Invocation};
use crate::java::platform::{cached_total_memory_mb, detect_rosetta_status_async};
use crate::java::{parse_mc_version_tuple, HostOs, HostPlatform, RosettaStatus};
use crate::mc::launcher::script::{write_launch_script_bound, BoundScriptTarget};
use crate::mc::{
    build_launch_command, export_launch_script, InstanceSubdirKind, LaunchBuildInput,
    ScriptPlatform, SharedPool, VersionJson,
};
use crate::storage::locks::validate_version_segment;
use crate::types::{InstanceConfig, JavaMode, LaunchAuthTokens, RiskLevel};
use crate::{DmcError, DmcResult};

#[path = "java_install.rs"]
mod java_install;

/// 下载并核验受管 Java 运行时。
pub(in crate::commands) use java_install::install_java;

/// 预览或导出脱敏独立启动脚本：`output_path: None` 走 L1 预览，传宿主机路径时强制经 L3 桌面审批防覆写。
pub(in crate::commands) async fn mc_export_script(
    ctx: Invocation<'_>,
    p: ExportScriptParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let instance = ctx.core().load_instance_async(&p.instance_id).await?;
    let game_dir = ctx
        .core()
        .resolve_instance_subdir_async(&p.instance_id, InstanceSubdirKind::Root)
        .await?;
    let (platform, output) = resolve_script_target(p.platform, p.output_path)?;
    let mut bound = None;
    if let Some(path) = output {
        let summary = "导出独立启动脚本到宿主机路径，可能覆盖同名文件。";
        if ctx.dispatcher.channel == DispatchChannel::OfflineCli {
            ctx.authorize(RiskLevel::Critical, &path.display().to_string(), summary)
                .await?;
        }
        let target = tokio::task::spawn_blocking(move || BoundScriptTarget::bind(&path))
            .await
            .map_err(|err| DmcError::internal(format!("绑定导出脚本路径任务异常: {err}")))??;
        ctx.authorize(
            RiskLevel::Critical,
            &target.path().display().to_string(),
            summary,
        )
        .await?;
        bound = Some(target);
    }

    validate_version_segment(&instance.game.mc_version)?;
    let pool = SharedPool::from_data_root(&ctx.core().paths()?.data_root);
    let version = load_or_download_version_json(&ctx, &pool, &instance.game.mc_version).await?;
    let (_, _, patch) = resolve_loader_patch(&ctx, &instance, &pool).await?;
    // 仅预览（`output_path` 为空）使用纯只读占位认证，避免静默刷新微软令牌并写回凭据库（INV-04）。
    let auth = if bound.is_some() {
        resolve_script_auth(&ctx, &instance).await?
    } else {
        resolve_preview_auth(&ctx, &instance).await
    };

    let target_os = match platform {
        ScriptPlatform::WindowsBat => HostOs::Windows,
        ScriptPlatform::PosixSh => match HostOs::current() {
            HostOs::Windows => HostOs::Linux,
            other => other,
        },
    };
    let java_path = resolve_script_java(&ctx, &instance, &version)
        .await
        .unwrap_or_else(|| PathBuf::from(target_os.java_executable_name()));
    let global_mem = ctx.core().with_config(|c| c.default_memory_mb).await;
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
        system_total_memory_mb: cached_total_memory_mb(),
        global_memory_mb: (global_mem >= 512).then_some(global_mem),
        quick_play_override: None,
        quick_play_singleplayer: None,
    })?;
    spec.working_dir = game_dir;

    let redactor = ctx.core().redactor().clone();
    let script = export_launch_script(&spec, platform, &redactor)?;
    let resolved_output = bound.as_ref().map(BoundScriptTarget::path);
    if let Some(target) = bound {
        tokio::task::spawn_blocking(move || {
            write_launch_script_bound(&target, &spec, platform, &redactor)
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
    let (state, install_command) =
        match detect_rosetta_status_async(HostPlatform::current()).await? {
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

fn resolve_script_target(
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
    Ok((inferred, Some(path)))
}

async fn resolve_preview_auth(ctx: &Invocation<'_>, instance: &InstanceConfig) -> LaunchAuthTokens {
    ctx.core()
        .with_config(|cfg| {
            let override_id = instance.account.override_account_id.trim();
            let acct = if !override_id.is_empty() {
                cfg.accounts.iter().find(|a| a.id == override_id)
            } else {
                cfg.default_account_id
                    .as_deref()
                    .and_then(|id| cfg.accounts.iter().find(|a| a.id == id))
                    .or_else(|| cfg.accounts.first())
            };
            LaunchAuthTokens {
                username: acct.map_or_else(|| "Player".to_owned(), |a| a.username.clone()),
                uuid: acct.map_or_else(
                    || "00000000000000000000000000000000".to_owned(),
                    |a| a.uuid.clone(),
                ),
                access_token: "0".to_owned(),
                user_type: "legacy".to_owned(),
                xuid: None,
                client_id: None,
                extra_jvm_args: Vec::new(),
            }
        })
        .await
}

async fn resolve_script_auth(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
) -> DmcResult<LaunchAuthTokens> {
    let has_account = !instance.account.override_account_id.trim().is_empty()
        || ctx.core().with_config(|c| !c.accounts.is_empty()).await;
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
            xuid: None,
            client_id: None,
            extra_jvm_args: Vec::new(),
        })
    }
}

async fn resolve_java_spec(ctx: &Invocation<'_>, mc_version: &str) -> (u32, Option<String>) {
    if let Ok(json_path) = ctx.core().paths().and_then(|paths| {
        SharedPool::from_data_root(&paths.data_root).version_json_path(mc_version)
    }) {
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

/// 匹配导出脚本使用的 Java，保留用户自定义路径和按版本清单探测的行为。
async fn resolve_script_java(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    version: &VersionJson,
) -> Option<PathBuf> {
    if instance.runtime.java_mode == JavaMode::Custom
        && !instance.runtime.java_path.trim().is_empty()
    {
        return Some(PathBuf::from(&instance.runtime.java_path));
    }
    let plan = tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => return None,
        res = ctx.core().match_java_for_mc(
            &instance.game.mc_version,
            version.required_java_major(),
            version.java_component(),
        ) => res.ok()?,
    };
    plan.existing_match.map(|j| j.path)
}
