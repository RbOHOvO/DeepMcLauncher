//! 全局配置增量更新、账号操作与按单实例指纹复核的启动命令入口。

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use serde_json::Value;
use uuid::Uuid;

use crate::mc::{supports_modern_quick_play, InstanceSubdirKind, SharedPool};
use crate::security::{evaluate_risk, RiskTarget};
use crate::storage::locks::validate_version_segment;
use crate::{DmcError, DmcResult, ErrorCode, JavaMode, LaunchRequest, LaunchStage, RiskLevel};

use super::handlers_install::{
    download_core_and_run_processors, load_asset_index, load_launch_version,
    resolve_loader_patch_with_installer,
};
use super::schema::{result, AccountId, ConfigUpdate, Empty, Launch, OfflineAccount};
use super::{check_cancel, CommandDispatcher, DispatchChannel, Invocation};

/// 锁外完成风险判定与 L2/L3 审批，审批通过后在 `AppCore::config_commit_lock` 内原子增量合并。
pub(super) async fn update_config(ctx: Invocation<'_>, p: ConfigUpdate) -> DmcResult<Value> {
    validate_data_root(p.data_root.as_ref().and_then(Option::as_deref))?;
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
    let changed_fields = summarize_changed_config_fields(&baseline, &proposed);
    let (target, summary) = match risk {
        RiskLevel::Critical => (
            match &proposed.data_root {
                Some(path) => path.display().to_string(),
                None => "系统默认数据根目录".into(),
            },
            format!("更改游戏数据根目录（重启后生效），同时更新字段：{changed_fields}。"),
        ),
        RiskLevel::Confirm => (
            format!(
                "{:?} {}:{}",
                proposed.network.proxy_kind,
                proposed.network.proxy_host.as_deref().unwrap_or("-"),
                proposed.network.proxy_port.unwrap_or(0)
            ),
            format!("更改全局网络代理配置（修改端点将自动解绑旧代理凭据），更新字段：{changed_fields}。"),
        ),
        RiskLevel::Safe => ("global_config".into(), format!("更新全局配置：{changed_fields}。")),
    };
    ctx.authorize(risk, &target, &summary).await?;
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

fn validate_data_root(path: Option<&Path>) -> DmcResult<()> {
    if path.is_some_and(|p| !p.is_absolute()) {
        return Err(DmcError::invalid_params("data_root 必须是绝对路径。"));
    }
    Ok(())
}

impl CommandDispatcher {
    /// 应用桌面宿主从原生选择框核销的目录；None 恢复系统默认目录。
    pub async fn apply_os_picked_data_root(
        &self,
        data_root: Option<PathBuf>,
        cancel: CancellationToken,
    ) -> DmcResult<crate::AppConfig> {
        if self.channel != DispatchChannel::DesktopUi {
            return Err(DmcError::approval_denied(
                "原生目录选择仅允许桌面界面调用。",
            ));
        }
        validate_data_root(data_root.as_deref())?;
        let baseline = self.core.config_snapshot().await.data_root;
        let target = data_root.as_deref().map_or_else(
            || "系统默认数据根目录".into(),
            |path| path.display().to_string(),
        );
        self.authorize_critical(
            "config.update",
            None,
            &target,
            "更改游戏数据根目录（重启后生效）。",
            &cancel,
        )
        .await?;
        self.core
            .mutate_config(move |config| {
                check_cancel(&cancel)?;
                if config.data_root != baseline {
                    return Err(DmcError::new(
                        ErrorCode::CloneBaseConflict,
                        "审批期间数据根目录已变更，请重新发起。",
                    ));
                }
                config.data_root = data_root;
                Ok(())
            })
            .await
    }
}

fn apply_patch(target: &mut crate::AppConfig, patch: &ConfigUpdate) {
    if let Some(data_root) = &patch.data_root {
        target.data_root = data_root.clone();
    }
    if let Some(mirrors) = &patch.mirrors {
        target.mirrors = mirrors.clone();
    }
    if let Some(network) = &patch.network {
        let mut next_net = network.apply_to(&target.network);
        // 更改代理协议、主机或端口时自动解绑沿用的旧代理凭据引用，防止把既有代理账密发往新端点（INV-04）。
        let endpoint_changed = target.network.proxy_kind != next_net.proxy_kind
            || target.network.proxy_host != next_net.proxy_host
            || target.network.proxy_port != next_net.proxy_port;
        if endpoint_changed
            && next_net.proxy_cred_key.is_some()
            && next_net.proxy_cred_key == target.network.proxy_cred_key
        {
            next_net.proxy_cred_key = None;
        }
        target.network = next_net;
    }
    if let Some(ai_enabled) = patch.ai_enabled {
        target.ai_enabled = ai_enabled;
    }
    if let Some(default_memory_mb) = patch.default_memory_mb {
        target.default_memory_mb = default_memory_mb;
    }
    if let Some(ms_client_id) = &patch.ms_client_id {
        target.ms_client_id = ms_client_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    if let Some(feed_url) = &patch.update_feed_url {
        target.update_feed_url = feed_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    if let Some(ui) = &patch.ui {
        target.ui = ui.clone();
    }
}

fn summarize_changed_config_fields(
    current: &crate::AppConfig,
    proposed: &crate::AppConfig,
) -> String {
    let mut fields = Vec::new();
    if current.data_root != proposed.data_root {
        fields.push("data_root");
    }
    if current.network != proposed.network {
        fields.push("network");
    }
    if current.mirrors != proposed.mirrors {
        fields.push("mirrors");
    }
    if current.ai_enabled != proposed.ai_enabled {
        fields.push("ai_enabled");
    }
    if current.default_memory_mb != proposed.default_memory_mb {
        fields.push("default_memory_mb");
    }
    if current.ms_client_id != proposed.ms_client_id {
        fields.push("ms_client_id");
    }
    if current.update_feed_url != proposed.update_feed_url {
        fields.push("update_feed_url");
    }
    if current.ui != proposed.ui {
        fields.push("ui");
    }
    if fields.is_empty() {
        "无变化".to_owned()
    } else {
        fields.join(", ")
    }
}

/// 读取账号列表、默认项及微软正版 Client ID 配置状态。
pub(super) async fn list_accounts(ctx: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    let config = ctx.core().config_snapshot().await;
    let (configured, source, custom_client_id) = ctx.core().microsoft_auth_status().await;
    Ok(serde_json::json!({
        "accounts": config.accounts,
        "default_account_id": config.default_account_id,
        "microsoft_auth": {
            "configured": configured,
            "source": source,
            "custom_client_id": custom_client_id,
        }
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
            .add_offline_account_with_skin(p.username, uuid, p.skin_url, p.set_as_default)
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
    check_cancel(&ctx.cancel)?;
    if ctx.core().is_instance_installing(&p.instance_id) {
        return Err(DmcError::instance_busy(
            "该版本正在安装中，请等待安装完成后再启动。",
        ));
    }
    let (instance, fingerprint) = ctx
        .core()
        .load_instance_with_fingerprint_async(&p.instance_id)
        .await?;
    let runtime = &instance.runtime;
    if runtime.java_mode == JavaMode::Custom || !runtime.extra_jvm_args.is_empty() {
        super::launch_trust::authorize_runtime(&ctx, &instance, &fingerprint).await?;
    }
    let game = &instance.game;
    validate_version_segment(&game.mc_version)?;
    let pool = SharedPool::from_data_root(&ctx.core().paths()?.data_root);
    let version = load_launch_version(&ctx, &pool, &game.mc_version).await?;
    let custom_java_authorized =
        runtime.java_mode == JavaMode::Custom && !runtime.java_path.trim().is_empty();
    let quick_play_singleplayer = match p
        .quick_play_singleplayer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(world) => {
            if world.contains(['/', '\\']) || matches!(world, "." | "..") {
                return Err(DmcError::sandbox_violation("存档名必须是单个世界目录名。"));
            }
            if !supports_modern_quick_play(&instance.game.mc_version) {
                return Err(DmcError::invalid_params(format!(
                    "Minecraft {} 不支持 --quickPlaySingleplayer 直进存档（需 1.20 及以上版本）。",
                    instance.game.mc_version
                )));
            }
            let saves_dir = ctx
                .core()
                .resolve_instance_subdir_async(&p.instance_id, InstanceSubdirKind::Saves)
                .await?;
            let world_dir = saves_dir.join(world);
            let world_ok = tokio::fs::metadata(&world_dir)
                .await
                .is_ok_and(|m| m.is_dir())
                && tokio::fs::metadata(world_dir.join("level.dat"))
                    .await
                    .is_ok_and(|m| m.is_file());
            if !world_ok {
                return Err(DmcError::not_found(format!(
                    "世界存档「{world}」不存在或缺少 level.dat。"
                )));
            }
            Some(world.to_owned())
        }
        None => None,
    };
    let request = LaunchRequest {
        instance_id: p.instance_id,
        clone_id: None,
        account_id_override: None,
        quick_play_server: None,
        quick_play_singleplayer,
        force_multi_launch: p.force_multi_launch,
    };
    result(
        ctx.core()
            .launch_instance_with_preflight(
                &request,
                &version,
                Some(&fingerprint),
                ctx.cancel.clone(),
                async {
                    check_cancel(&ctx.cancel)?;
                    ctx.core().events().publish_launch_stage(
                        &instance.id,
                        None,
                        LaunchStage::VerifyFiles,
                    );
                    let (extra_libs, _, patch, installer_path) =
                        resolve_loader_patch_with_installer(&ctx, &instance, &pool, false).await?;
                    let asset_index = load_asset_index(&ctx, &pool, &version).await?;
                    // 快速核验并补齐缺失的依赖库、资源与加载器处理器产物。
                    download_core_and_run_processors(
                        &ctx,
                        &instance,
                        &fingerprint,
                        custom_java_authorized,
                        &version,
                        &pool,
                        extra_libs,
                        asset_index,
                        installer_path,
                        "mc.launch",
                    )
                    .await?;
                    Ok(patch.map(Cow::Owned))
                },
            )
            .await?,
    )
}
