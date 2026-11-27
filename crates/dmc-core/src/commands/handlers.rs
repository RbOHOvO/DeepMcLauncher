//! 将 Java、实例、快照、存档及停机指令接入应用层。

use std::path::Path;

use chrono::Utc;
use schemars::schema_for;
use serde_json::Value;

use crate::mc::InstanceSubdirKind;
use crate::security::{evaluate_risk, resolve_in_sandbox, RiskTarget};
use crate::storage::locks::validate_version_segment;
use crate::storage::validate_id;
use crate::{
    AppConfig, DmcError, DmcResult, ErrorCode, GameSpec, InstanceConfig, LoaderKind,
    SandboxAccessMode,
};

use super::schema::*;
use super::{authorize_instance, Invocation};

/// 读取当前能力快照。
pub(super) async fn status(ctx: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    result(ctx.core().capabilities_snapshot().await)
}

/// 读取当前全局配置。
pub(super) async fn get_config(ctx: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    result(ctx.core().config_snapshot().await)
}

/// 导出配置类型的 Schema。
pub(super) async fn config_schema(_: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    result(schema_for!(AppConfig))
}

/// 读取已缓存的本机与共享池 Java 列表（未缓存时自动探测一次）。
pub(super) async fn list_java(ctx: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => Err(super::cancelled()),
        scan = ctx.core().probe_local_java_cached() => result(scan?),
    }
}

/// 强制重新扫描本机和共享池 Java 并刷新缓存。
pub(super) async fn scan_java(ctx: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => Err(super::cancelled()),
        scan = ctx.core().probe_local_java() => result(scan?),
    }
}

/// 列出正式实例。
pub(super) async fn list_instances(ctx: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    let core = ctx.core().clone();
    tokio::task::spawn_blocking(move || result(core.list_instances()?))
        .await
        .map_err(|err| DmcError::internal(format!("Instance listing task failed: {err}")))?
}

/// 读取单个实例的配置。
pub(super) async fn get_instance(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    result(ctx.core().load_instance(&p.instance_id)?)
}

/// 判级并创建实例。
pub(super) async fn create_instance(ctx: Invocation<'_>, p: CreateInstance) -> DmcResult<Value> {
    let config = match p {
        CreateInstance::Wrapped(p) => p.config,
        CreateInstance::Full(config) => config,
        CreateInstance::Basic(p) => {
            let mut config = InstanceConfig::new(
                p.id,
                p.name,
                Utc::now().to_rfc3339(),
                GameSpec {
                    mc_version: p.mc_version,
                    loader: p.loader.unwrap_or(LoaderKind::Vanilla),
                    loader_version: p.loader_version,
                },
            );
            config.hooks = p.hooks;
            config
        }
    };
    validate_id(&config.id)?;
    validate_version_segment(&config.game.mc_version)?;
    if !config.game.loader_version.is_empty() {
        validate_version_segment(&config.game.loader_version)?;
    }
    config.validate()?;
    let risk = evaluate_risk(
        "instance.create",
        RiskTarget::CreateInstance { proposed: &config },
    )?;
    ctx.authorize(risk, &config.id, "该实例的钩子会在游戏启动前或退出后运行。")
        .await?;
    let _config_guard = ctx.lock_instance_config().await?;
    ctx.core().create_instance(&config).await?;
    result(config)
}

/// 按现有指纹更新实例。
pub(super) async fn update_instance(ctx: Invocation<'_>, p: UpdateInstance) -> DmcResult<Value> {
    let _config_guard = ctx.lock_instance_config().await?;
    let p = p.into_patch();
    let (current, fingerprint) = ctx.core().load_instance_with_fingerprint(&p.instance_id)?;
    if p.mutation_rev
        .is_some_and(|rev| rev != current.mutation_rev)
    {
        return Err(DmcError::new(
            ErrorCode::CloneBaseConflict,
            "实例修订号已变更。",
        ));
    }
    let mut proposed = InstanceConfig {
        name: p.name.unwrap_or_else(|| current.name.clone()),
        group: p.group.unwrap_or_else(|| current.group.clone()),
        starred: p.starred.unwrap_or(current.starred),
        icon: p.icon.unwrap_or_else(|| current.icon.clone()),
        game: p.game.unwrap_or_else(|| current.game.clone()),
        runtime: p.runtime.unwrap_or_else(|| current.runtime.clone()),
        account: p.account.unwrap_or_else(|| current.account.clone()),
        hooks: p.hooks.unwrap_or_else(|| current.hooks.clone()),
        ..current.clone()
    };
    validate_version_segment(&proposed.game.mc_version)?;
    if !proposed.game.loader_version.is_empty() {
        validate_version_segment(&proposed.game.loader_version)?;
    }
    let risk = evaluate_risk(
        "instance.update",
        RiskTarget::InstanceConfig {
            current: &current,
            proposed: &proposed,
            is_clone: false,
        },
    )?;
    ctx.authorize(risk, &p.instance_id, "该变更会修改实例的启动或退出钩子。")
        .await?;
    ctx.core()
        .save_instance_with_fingerprint(&mut proposed, Some(&fingerprint))
        .await?;
    result(proposed)
}

/// 审批后删除正式实例。
pub(super) async fn delete_instance(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    authorize_instance(&ctx, &p.instance_id, None, "永久删除正式实例及其中的存档。").await?;
    let _config_guard = ctx.lock_instance_config().await?;
    ctx.core()
        .delete_instance_after_approval(&p.instance_id)
        .await?;
    Ok(Value::Null)
}

/// 列出实例快照。
pub(super) async fn list_snapshots(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    result(ctx.core().list_instance_snapshots(&p.instance_id).await?)
}

/// 手动拍摄实例快照。
pub(super) async fn create_snapshot(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    result(ctx.core().create_instance_snapshot(&p.instance_id).await?)
}

/// 删除实例的一份历史配置快照。
pub(super) async fn delete_snapshot(ctx: Invocation<'_>, p: SnapshotId) -> DmcResult<Value> {
    ctx.core()
        .delete_instance_snapshot(&p.instance_id, &p.snapshot_id)
        .await?;
    Ok(Value::Null)
}

/// 检查快照回滚所需文件。
pub(super) async fn preflight_rollback(ctx: Invocation<'_>, p: SnapshotId) -> DmcResult<Value> {
    result(
        ctx.core()
            .preflight_instance_rollback(&p.instance_id, &p.snapshot_id)
            .await?,
    )
}

/// 应用选定快照。
pub(super) async fn rollback_snapshot(ctx: Invocation<'_>, p: Rollback) -> DmcResult<Value> {
    let _config_guard = ctx.lock_instance_config().await?;
    ctx.core()
        .rollback_instance_snapshot(&p.instance_id, &p.snapshot_id, p.skip_missing)
        .await?;
    Ok(Value::Null)
}

/// 恢复中断的实例操作。
pub(super) async fn recover_pending(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    let _config_guard = ctx.lock_instance_config().await?;
    result(
        ctx.core()
            .recover_instance_pending_op(&p.instance_id)
            .await?,
    )
}

/// 列出实例内的存档。
pub(super) async fn list_saves(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    result(ctx.core().list_instance_saves(&p.instance_id).await?)
}

/// 创建一个存档备份。
pub(super) async fn backup_save(ctx: Invocation<'_>, p: SaveName) -> DmcResult<Value> {
    result(
        ctx.core()
            .backup_instance_save(&p.instance_id, &p.save_name)
            .await?,
    )
}

/// 审批后删除正式存档。
pub(super) async fn delete_save(ctx: Invocation<'_>, p: SaveName) -> DmcResult<Value> {
    authorize_instance(
        &ctx,
        &p.instance_id,
        Some(&p.save_name),
        "永久删除正式存档。",
    )
    .await?;
    ctx.core()
        .delete_instance_save(&p.instance_id, &p.save_name, true)
        .await?;
    Ok(Value::Null)
}

/// 校验备份来源，审批后还原。
pub(super) async fn restore_save(ctx: Invocation<'_>, p: RestoreSave) -> DmcResult<Value> {
    let input = &p.backup_zip_path;
    let name = input
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.ends_with(".zip"))
        .ok_or_else(|| DmcError::invalid_params("备份必须是 ZIP 文件。"))?;
    let root = ctx
        .core()
        .resolve_instance_subdir(&p.instance_id, InstanceSubdirKind::Root)?;
    let relative = Path::new(".dmc/save_backups").join(name);
    let expected = root.join(&relative);
    if (input != Path::new(name) && input != &expected)
        || resolve_in_sandbox(&root, relative, SandboxAccessMode::CoreInternal)? != expected
    {
        return Err(DmcError::sandbox_violation(
            "备份必须位于此实例的存档备份目录。",
        ));
    }
    authorize_instance(
        &ctx,
        &p.instance_id,
        Some(&p.target_save_name),
        "还原备份，可能覆盖正式存档。",
    )
    .await?;
    result(
        ctx.core()
            .restore_instance_save(&p.instance_id, &p.backup_zip_path, &p.target_save_name)
            .await?,
    )
}

/// 请求停止受核心追踪的运行。
pub(super) async fn stop(ctx: Invocation<'_>, p: RunId) -> DmcResult<Value> {
    ctx.core().stop_run(&p.run_id).await?;
    Ok(Value::Null)
}

/// 解析标准实例子目录。
pub(super) async fn subdir(ctx: Invocation<'_>, p: Subdir) -> DmcResult<Value> {
    result(ctx.core().resolve_instance_subdir(&p.instance_id, p.kind)?)
}
