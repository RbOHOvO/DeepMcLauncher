//! 全局配置增量更新、账号操作与按单实例指纹复核的启动命令入口。

use std::path::PathBuf;

use serde_json::Value;
use uuid::Uuid;

use crate::mc::{
    FabricLoader, ForgeLoader, NeoForgeLoader, QuiltLoader, SharedPool, VersionJson,
    FABRIC_META_BASE_URL, FORGE_MAVEN_BASE_URL, NEOFORGE_MAVEN_BASE_URL, QUILT_META_BASE_URL,
};
use crate::net::DEFAULT_BMCLAPI_BASE_URL;
use crate::security::{evaluate_risk, RiskTarget};
use crate::storage::locks::validate_version_segment;
use crate::{
    DmcError, DmcResult, ErrorCode, JavaMode, LaunchRequest, LoaderInstallRequest, LoaderKind,
    ModLoader, RiskLevel,
};

use super::schema::{result, AccountId, ConfigUpdate, Empty, Launch, OfflineAccount};
use super::{check_cancel, Invocation};

/// 锁外完成风险判定与 L2/L3 审批，审批通过后在 `AppCore::config_commit_lock` 内原子增量合并。
pub(super) async fn update_config(ctx: Invocation<'_>, p: ConfigUpdate) -> DmcResult<Value> {
    if let Some(Some(path)) = &p.data_root {
        if !path.is_absolute() {
            return Err(DmcError::invalid_params("data_root 必须是绝对路径。"));
        }
    }
    let baseline = ctx.core().config_snapshot().await;
    let mut proposed = baseline.clone();
    apply_patch(&mut proposed, &p);
    proposed.validate()?;

    let risk = evaluate_risk(
        "config.update",
        RiskTarget::GlobalConfig {
            current: &baseline,
            proposed: &proposed,
        },
    )?;
    let (target, summary) = match risk {
        RiskLevel::Critical => (
            match &proposed.data_root {
                Some(path) => path.display().to_string(),
                None => "系统默认数据根目录".into(),
            },
            "更改游戏数据根目录，重启后生效。",
        ),
        RiskLevel::Confirm => (
            format!(
                "{:?} {}:{}",
                proposed.network.proxy_kind,
                proposed.network.proxy_host.as_deref().unwrap_or("-"),
                proposed.network.proxy_port.unwrap_or(0)
            ),
            "更改全局网络代理配置。",
        ),
        RiskLevel::Safe => ("global_config".into(), "更新全局配置。"),
    };
    ctx.authorize(risk, &target, summary).await?;
    check_cancel(&ctx.cancel)?;

    let baseline_data_root = baseline.data_root;
    let updated = ctx
        .core()
        .mutate_config(move |latest| {
            // L3 改目录在审批期间若发生并发修改，拒绝覆盖并提示重试。
            if risk == RiskLevel::Critical && latest.data_root != baseline_data_root {
                return Err(DmcError::new(
                    ErrorCode::CloneBaseConflict,
                    "审批期间数据根目录已变更，请重新发起。",
                ));
            }
            let mut merged = latest.clone();
            apply_patch(&mut merged, &p);
            let actual_risk = evaluate_risk(
                "config.update",
                RiskTarget::GlobalConfig {
                    current: latest,
                    proposed: &merged,
                },
            )?;
            if actual_risk > risk {
                return Err(DmcError::new(
                    ErrorCode::CloneBaseConflict,
                    "审批期间全局配置已发生更高风险漂移，请重新发起。",
                ));
            }
            *latest = merged;
            Ok(())
        })
        .await?;
    result(updated)
}

fn apply_patch(target: &mut crate::AppConfig, patch: &ConfigUpdate) {
    if let Some(data_root) = &patch.data_root {
        target.data_root = data_root.clone();
    }
    if let Some(mirrors) = &patch.mirrors {
        target.mirrors = mirrors.clone();
    }
    if let Some(network) = &patch.network {
        target.network = network.clone();
    }
    if let Some(ai_enabled) = patch.ai_enabled {
        target.ai_enabled = ai_enabled;
    }
    if let Some(ui) = &patch.ui {
        target.ui = ui.clone();
    }
}

/// 读取账号列表及默认项。
pub(super) async fn list_accounts(ctx: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    let config = ctx.core().config_snapshot().await;
    Ok(serde_json::json!({
        "accounts": config.accounts,
        "default_account_id": config.default_account_id
    }))
}

/// 登记新的离线账号（由 `AppCore::config_commit_lock` 串行提交）。
pub(super) async fn create_offline(ctx: Invocation<'_>, p: OfflineAccount) -> DmcResult<Value> {
    let uuid = p
        .custom_uuid
        .map(|id| Uuid::parse_str(&id))
        .transpose()
        .map_err(|_| DmcError::invalid_params("custom_uuid 不是合法 UUID。"))?;
    check_cancel(&ctx.cancel)?;
    result(
        ctx.core()
            .add_offline_account(p.username, uuid, p.set_as_default)
            .await?,
    )
}

/// 在 `AppCore::config_commit_lock` 内原子设定已有默认账号。
pub(super) async fn set_default(ctx: Invocation<'_>, p: AccountId) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let account_id = p.account_id;
    ctx.core()
        .mutate_config(move |cfg| {
            if !cfg.accounts.iter().any(|a| a.id == account_id) {
                return Err(DmcError::not_found("指定账号不存在。"));
            }
            cfg.default_account_id = Some(account_id);
            Ok(())
        })
        .await?;
    Ok(Value::Null)
}

/// 从已安装版本启动：L3 弹窗显式呈现脱敏后的 `java_path` 与 `extra_jvm_args`，
/// 按单实例锁内指纹复核取代跨实例全局锁，并尊重 BMCLAPI 镜像与本地 Java 路径。
pub(super) async fn launch(ctx: Invocation<'_>, p: Launch) -> DmcResult<Value> {
    let (instance, fingerprint) = ctx.core().load_instance_with_fingerprint(&p.instance_id)?;
    let runtime = &instance.runtime;
    if runtime.java_mode == JavaMode::Custom || !runtime.extra_jvm_args.is_empty() {
        let java_label = if runtime.java_mode == JavaMode::Custom {
            runtime.java_path.as_str()
        } else {
            "auto"
        };
        let args_label = if runtime.extra_jvm_args.is_empty() {
            "(none)".to_owned()
        } else {
            runtime.extra_jvm_args.join(" ")
        };
        let target = format!(
            "{} | java={} | extra_jvm_args={}",
            instance.id, java_label, args_label
        );
        ctx.authorize(
            RiskLevel::Critical,
            &target,
            "使用自定义 Java 或 JVM 参数启动游戏。",
        )
        .await?;
    }
    let game = &instance.game;
    validate_version_segment(&game.mc_version)?;
    let pool = SharedPool::from_data_root(&ctx.core().paths()?.data_root);
    let metadata = tokio::fs::read(pool.version_json_path(&game.mc_version)).await?;
    let version: VersionJson = serde_json::from_slice(&metadata)?;
    if version.id != game.mc_version || !pool.client_jar_path(&game.mc_version).is_file() {
        return Err(DmcError::not_found(
            "共享池缺少匹配的版本清单或客户端 JAR。",
        ));
    }
    let patch = if game.loader == LoaderKind::Vanilla {
        None
    } else {
        validate_version_segment(&game.loader_version)?;
        let cfg = ctx.core().config_snapshot().await;
        let http = ctx.core().net_client().current_http();
        let java_path = resolve_loader_java(&ctx, &instance, &version).await;
        let request = LoaderInstallRequest {
            mc_version: game.mc_version.clone(),
            loader_version: game.loader_version.clone(),
            pool_dir: pool.pool_root().to_owned(),
            java_path,
        };
        let use_bmclapi = cfg.mirrors.bmclapi.enabled && game.loader != LoaderKind::Quilt;
        let primary = build_loader(game.loader, http.clone(), use_bmclapi)
            .install_profile(&request, ctx.cancel.clone())
            .await;
        let resolved = match primary {
            Ok(patch) => patch,
            Err(err)
                if use_bmclapi
                    && cfg.mirrors.mojang.enabled
                    && err.code != ErrorCode::Cancelled =>
            {
                build_loader(game.loader, http, false)
                    .install_profile(&request, ctx.cancel.clone())
                    .await?
            }
            Err(err) => return Err(err),
        };
        Some(resolved)
    };
    let request = LaunchRequest {
        instance_id: p.instance_id,
        clone_id: None,
        account_id_override: None,
        quick_play_server: None,
        force_multi_launch: p.force_multi_launch,
    };
    result(
        ctx.core()
            .launch_instance_with_expected_fingerprint(
                &request,
                &version,
                patch.as_ref(),
                Some(&fingerprint),
                ctx.cancel.clone(),
            )
            .await?,
    )
}

fn build_loader(kind: LoaderKind, http: reqwest::Client, use_bmclapi: bool) -> Box<dyn ModLoader> {
    let bmcl = DEFAULT_BMCLAPI_BASE_URL.trim_end_matches('/');
    match kind {
        LoaderKind::Vanilla => unreachable!(),
        LoaderKind::Fabric => Box::new(FabricLoader::with_base_url(
            http,
            if use_bmclapi {
                format!("{bmcl}/fabric-meta")
            } else {
                FABRIC_META_BASE_URL.to_owned()
            },
            false,
        )),
        LoaderKind::NeoForge => Box::new(NeoForgeLoader::with_base_url(
            http,
            if use_bmclapi {
                format!("{bmcl}/maven")
            } else {
                NEOFORGE_MAVEN_BASE_URL.to_owned()
            },
        )),
        LoaderKind::Forge => Box::new(ForgeLoader::with_base_url(
            http,
            if use_bmclapi {
                format!("{bmcl}/maven")
            } else {
                FORGE_MAVEN_BASE_URL.to_owned()
            },
        )),
        LoaderKind::Quilt => Box::new(QuiltLoader::with_base_url(http, QUILT_META_BASE_URL)),
    }
}

async fn resolve_loader_java(
    ctx: &Invocation<'_>,
    instance: &crate::InstanceConfig,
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
