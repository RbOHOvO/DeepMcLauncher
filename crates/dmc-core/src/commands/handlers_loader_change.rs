//! 已安装版本原地变更加载器（补装 / 升级 / 切换加载器或退回原版）。
//!
//! 严格守住 `INV-06`：持单实例安装守卫、变更前自动拍摄配置快照、经乐观锁保存 `instance.toml`，
//! 若拉取新加载器依赖失败或用户取消，自动还原原 `(loader, loader_version)` 防止半残状态。

use serde_json::{json, Value};

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::storage::locks::validate_version_segment;
use crate::storage::validate_id;
use crate::types::LoaderKind;

use super::super::schema_gui::{ChangeLoaderParams, InstallInstanceParams};
use super::super::{check_cancel, Invocation};
use super::mc_install_instance_with_label;

/// 变更已装实例的模组加载器（支持原版补装、版本升级或切回原版）并按需补齐共享池依赖。
pub(in crate::commands) async fn mc_change_loader(
    ctx: Invocation<'_>,
    p: ChangeLoaderParams,
) -> DmcResult<Value> {
    change_loader(ctx, p).await.map_err(|mut error| {
        error.rolled_back.get_or_insert(false);
        error
    })
}

async fn change_loader(ctx: Invocation<'_>, p: ChangeLoaderParams) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    validate_id(&p.instance_id)?;
    let loader_version = if p.loader == LoaderKind::Vanilla {
        String::new()
    } else {
        let trimmed = p.loader_version.trim();
        if trimmed.is_empty() {
            return Err(DmcError::invalid_params("请选择有效的模组加载器版本号。"));
        }
        validate_version_segment(trimmed)?;
        trimmed.to_owned()
    };

    let _install_guard = ctx.core().begin_instance_install(&p.instance_id)?;
    let (original, updated_after_save, change_commit) = {
        let _config_guard = ctx.lock_instance_config().await?;
        let (original, orig_fp) = ctx
            .core()
            .load_instance_with_fingerprint_async(&p.instance_id)
            .await?;
        let changed =
            original.game.loader != p.loader || original.game.loader_version != loader_version;
        if changed {
            // 变更前强制拍摄前置快照（同时核验活跃进程与 pending_op），支持在「配置快照」页一键回滚。
            let snap = ctx.core().create_instance_snapshot(&p.instance_id).await?;
            let mut proposed = original.clone();
            proposed.game.loader = p.loader;
            proposed.game.loader_version = loader_version.clone();
            let saved_fp = ctx
                .core()
                .save_instance_with_fingerprint(&mut proposed, Some(&orig_fp))
                .await?;
            (original, proposed, Some((saved_fp, snap.snapshot_id)))
        } else {
            (original.clone(), original, None)
        }
    };

    if !p.install_core {
        return Ok(json!({
            "instance": updated_after_save,
            "changed": change_commit.is_some(),
            "downloaded_files": 0,
            "downloaded_bytes": 0,
            "required_java_major": null,
            "recommended_companion_mods": [],
        }));
    }

    let install_res = mc_install_instance_with_label(
        Invocation {
            dispatcher: ctx.dispatcher,
            request: ctx.request,
            cancel: ctx.cancel.clone(),
            confirmed: ctx.confirmed,
            session_id: ctx.session_id,
            call_id: ctx.call_id,
        },
        InstallInstanceParams {
            instance_id: p.instance_id.clone(),
            download_assets: true,
        },
        "mc.change_loader",
    )
    .await;

    match install_res {
        Ok(mut summary) => {
            let updated = ctx.core().load_instance_async(&p.instance_id).await?;
            if let Some(obj) = summary.as_object_mut() {
                let downloaded = obj
                    .get("downloaded_files")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                obj.insert(
                    "changed".to_owned(),
                    Value::Bool(change_commit.is_some() || downloaded > 0),
                );
                obj.insert("instance".to_owned(), serde_json::to_value(&updated)?);
            }
            Ok(summary)
        }
        Err(mut err) => {
            if let Some((saved_fp, pre_snapshot_id)) = change_commit {
                let _config_guard = ctx.dispatcher.instance_config.lock().await;
                let mut rollback = updated_after_save;
                rollback.game.loader = original.game.loader;
                rollback.game.loader_version = original.game.loader_version;
                match ctx
                    .core()
                    .save_instance_with_fingerprint(&mut rollback, Some(&saved_fp))
                    .await
                {
                    Ok(_) => err.rolled_back = Some(true),
                    Err(rb_err) if rb_err.code == ErrorCode::CloneBaseConflict => {
                        return Err(DmcError::new(
                            ErrorCode::CloneBaseConflict,
                            format!(
                                "加载器补齐失败（{}），且期间版本配置已被并发修改，已保留最新配置未覆盖（前置快照 ID：{pre_snapshot_id}）。",
                                err.message
                            ),
                        )
                        .with_hint(format!(
                            "如需恢复变更前状态，可在配置快照页回滚至前置快照 {pre_snapshot_id}。"
                        )));
                    }
                    Err(rb_err) => {
                        err.message = format!(
                            "{}（自动回滚加载器配置失败，前置快照 ID：{pre_snapshot_id}，原因：{}）",
                            err.message, rb_err.message
                        );
                        let rb_hint =
                            format!("前置快照 ID：{pre_snapshot_id}（可在配置快照页手动恢复）。");
                        err.hint = Some(match err.hint.take() {
                            Some(existing) if !existing.is_empty() => {
                                format!("{existing} {rb_hint}")
                            }
                            _ => rb_hint,
                        });
                    }
                }
            }
            Err(err)
        }
    }
}
