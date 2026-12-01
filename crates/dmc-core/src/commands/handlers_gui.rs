//! 查询磁盘与回收区用量，执行回收区淘汰并更新镜像、代理凭据。

use chrono::Utc;
use serde_json::{json, Value};
use sysinfo::Disks;

use crate::auth::normalize_proxy_cred_key;
use crate::storage::{TRASH_MAX_AGE_SECS, TRASH_MAX_BYTES};
use crate::types::{RedactedSecret, RiskLevel};
use crate::{DmcError, DmcResult};

use super::schema::Empty;
use super::schema_gui::{SetMirrorEnabled, SetProxyCredentials, TrashEvictParams};
use super::{check_cancel, Invocation};

/// 列出宿主机各挂载盘可用/总容量，以及当前 `app_dir`、`data_root` 与回收区字节汇总。
pub(super) async fn system_disk_space(ctx: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let (app_dir, data_root) = match ctx.core().paths() {
        Ok(paths) => (Some(paths.app_dir.clone()), Some(paths.data_root.clone())),
        Err(_) => (None, ctx.core().with_config(|c| c.data_root.clone()).await),
    };
    let db_opt = ctx.core().db_opt().cloned();
    let (trash_bytes, disks) = tokio::task::spawn_blocking(move || -> DmcResult<_> {
        let trash_bytes = match db_opt {
            Some(db) => db.total_trash_bytes()?,
            None => 0,
        };
        let disks = Disks::new_with_refreshed_list()
            .list()
            .iter()
            .map(|d| {
                json!({
                    "name": d.name().to_string_lossy(),
                    "mount_point": d.mount_point(),
                    "available_bytes": d.available_space(),
                    "total_bytes": d.total_space(),
                })
            })
            .collect::<Vec<_>>();
        Ok((trash_bytes, disks))
    })
    .await
    .map_err(|err| DmcError::internal(format!("磁盘空间探测任务异常: {err}")))??;

    Ok(json!({
        "disks": disks,
        "app_dir": app_dir,
        "data_root": data_root,
        "trash_bytes": trash_bytes,
    }))
}

/// 列出本地回收区全部条目、当前总占用字节数及默认配额上限。
pub(super) async fn trash_list(ctx: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let db = ctx.core().db()?.clone();
    let (entries, total_bytes) = tokio::task::spawn_blocking(move || -> DmcResult<_> {
        Ok((db.list_trash_entries()?, db.total_trash_bytes()?))
    })
    .await
    .map_err(|err| DmcError::internal(format!("读取回收区列表失败: {err}")))??;

    Ok(json!({
        "entries": entries,
        "total_bytes": total_bytes,
        "max_bytes": TRASH_MAX_BYTES,
        "max_age_secs": TRASH_MAX_AGE_SECS,
    }))
}

/// 按容量配额与保留期执行回收区淘汰（自动豁免 `pending_op.json`、在途回滚租约并优先保留绝版本地 Mod）。
pub(super) async fn trash_evict(ctx: Invocation<'_>, p: TrashEvictParams) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let max_bytes = p.max_bytes.unwrap_or(TRASH_MAX_BYTES);
    let max_age_secs = p.max_age_secs.unwrap_or(TRASH_MAX_AGE_SECS);
    if max_age_secs < 0 {
        return Err(DmcError::invalid_params("max_age_secs 不能为负数。"));
    }
    let trash = ctx.core().trash_store()?;
    let now_unix = Utc::now().timestamp();
    let report =
        tokio::task::spawn_blocking(move || trash.evict(max_bytes, max_age_secs, now_unix))
            .await
            .map_err(|err| DmcError::internal(format!("回收区淘汰任务失败: {err}")))??;

    Ok(json!({
        "evicted_entries": report.evicted_entries,
        "evicted_bytes": report.evicted_bytes,
        "remaining_bytes": report.remaining_bytes,
    }))
}

/// 动态启用或禁用指定下载镜像（关闭 BMCLAPI 时立即取消在途镜像连接并无缝回退官方源）。
pub(super) async fn set_mirror_enabled(
    ctx: Invocation<'_>,
    p: SetMirrorEnabled,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    ctx.core()
        .set_mirror_enabled(p.mirror_id.trim(), p.enabled)
        .await?;
    let mirrors = ctx.core().with_config(|c| c.mirrors.clone()).await;
    Ok(json!({
        "mirror_id": p.mirror_id.trim(),
        "enabled": p.enabled,
        "mirrors": mirrors,
    }))
}

/// 经 L2 确认后将代理用户名与密码加密写入 `credentials.enc`，全程登记至 `Redactor` 且零明文回显。
pub(super) async fn set_proxy_credentials(
    ctx: Invocation<'_>,
    p: SetProxyCredentials,
) -> DmcResult<Value> {
    if !p.password.is_empty() && p.password != "0" {
        ctx.core()
            .redactor()
            .try_register("proxy_auth", &p.password)?;
    }
    let key = normalize_proxy_cred_key(&p.cred_key)?.to_owned();
    if p.username.trim().is_empty() || p.password.is_empty() {
        return Err(DmcError::invalid_params("代理用户名与密码不能为空。"));
    }
    ctx.authorize(RiskLevel::Confirm, &key, "保存或更新网络代理账号密码。")
        .await?;
    check_cancel(&ctx.cancel)?;

    let saved_key = ctx
        .core()
        .save_proxy_credentials(&key, &p.username, RedactedSecret::new(p.password))
        .await?;
    Ok(json!({ "cred_key": saved_key }))
}
