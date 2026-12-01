//! 解析受信启动目录、选择对应写锁，并在启动前恢复中断的存档还原。

use std::path::PathBuf;
use std::sync::Arc;

use crate::storage::locks::InstanceGuard;
use tokio_util::sync::CancellationToken;

use crate::storage::{validate_id, AppDb};
use crate::types::{InstanceConfig, LaunchRequest};
use crate::{DmcError, DmcResult, ErrorCode};

use super::{AppCore, PersistentState};

impl AppCore {
    /// 副本锁与正式实例隔离；强制多开仍须与配置改写互斥。
    pub(super) async fn acquire_launch_lock(
        &self,
        instance_id: &str,
        clone_id: Option<&str>,
        force_multi_launch: bool,
        db: &AppDb,
    ) -> DmcResult<InstanceGuard> {
        match clone_id {
            Some(cid) => self
                .instance_locks
                .acquire_for_clone(cid, db)
                .await
                .map(InstanceGuard::local),
            None if !force_multi_launch => {
                self.instance_locks.acquire_for_write(instance_id, db).await
            }
            None => self.instance_locks.acquire_scoped(instance_id, db).await,
        }
    }

    pub(super) fn require_no_install_in_progress(
        &self,
        instance_id: &str,
        clone_id: Option<&str>,
    ) -> DmcResult<()> {
        if clone_id.is_none() && self.is_instance_installing(instance_id) {
            return Err(DmcError::instance_busy(
                "该版本正在安装中，请等待安装完成后再启动。",
            ));
        }
        Ok(())
    }
}

pub(super) struct LaunchTarget {
    pub(super) config: InstanceConfig,
    pub(super) game_dir: PathBuf,
    fingerprint: String,
}

impl LaunchTarget {
    pub(super) fn verify_expected_fingerprint(&self, expected: Option<&str>) -> DmcResult<()> {
        if expected.is_some_and(|fp| fp != self.fingerprint) {
            return Err(configuration_changed());
        }
        Ok(())
    }

    /// 耗时准备在锁外完成，因此锁内须重新核验配置和未提交事务后才能启动。
    pub(super) async fn lock_for_spawn(
        &self,
        core: &AppCore,
        p: &Arc<PersistentState>,
        request: &LaunchRequest,
        cancel: &CancellationToken,
    ) -> DmcResult<InstanceGuard> {
        let clone_id = request.clone_id.as_deref();
        let lock_fut = core.acquire_launch_lock(
            &request.instance_id,
            clone_id,
            request.force_multi_launch,
            &p.db,
        );
        let guard = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(DmcError::cancelled("Launch cancelled while waiting for instance lock"));
            }
            res = lock_fut => res?,
        };

        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Launch cancelled before process spawn"));
        }

        // 锁内拦截半残标记、在途安装态，并对 `mutation_rev` 与原始 TOML SHA-256 做乐观锁复核，防止准备期间配置已被改写。
        core.require_no_install_in_progress(&request.instance_id, clone_id)?;
        let latest = resolve_trusted_target_async(p, &request.instance_id, clone_id, true).await?;
        if latest.config.mutation_rev != self.config.mutation_rev
            || latest.fingerprint != self.fingerprint
        {
            return Err(configuration_changed());
        }
        if clone_id.is_none() {
            recover_saves_before_launch(self.game_dir.clone(), &p.db, &request.instance_id).await?;
        }
        Ok(guard)
    }
}

fn configuration_changed() -> DmcError {
    DmcError::new(
        ErrorCode::CloneBaseConflict,
        "Instance configuration changed during launch preparation; please retry launch",
    )
}

/// 从受信任根目录解析目标配置、原始 TOML SHA-256 指纹与受限游戏目录；
/// 副本启动时同时校验登记来源和配置 ID，防止跨实例借用副本。
fn resolve_trusted_target(
    p: &PersistentState,
    instance_id: &str,
    clone_id: Option<&str>,
) -> DmcResult<LaunchTarget> {
    validate_id(instance_id)?;
    match clone_id {
        None => {
            let (cfg, fp) = p
                .instance_store
                .load_instance_with_fingerprint(instance_id)?;
            let dir = p.paths.instances_dir().join(&cfg.id);
            Ok(LaunchTarget {
                config: cfg,
                fingerprint: fp,
                game_dir: dir,
            })
        }
        Some(cid) => {
            let dir =
                crate::mc::clones::clone_root_for_instance(&p.paths.data_root, instance_id, cid)?;
            let (clone_cfg, fp) = p.instance_store.load_clone_with_fingerprint(cid)?;
            if clone_cfg.id != instance_id {
                return Err(DmcError::invalid_params(format!(
                    "Clone '{cid}' belongs to instance '{}', not '{instance_id}'",
                    clone_cfg.id
                )));
            }
            Ok(LaunchTarget {
                config: clone_cfg,
                fingerprint: fp,
                game_dir: dir,
            })
        }
    }
}

pub(super) async fn resolve_trusted_target_async(
    p: &Arc<PersistentState>,
    instance_id: &str,
    clone_id: Option<&str>,
    check_pending: bool,
) -> DmcResult<LaunchTarget> {
    let (p, id, cid) = (
        Arc::clone(p),
        instance_id.to_owned(),
        clone_id.map(str::to_owned),
    );
    tokio::task::spawn_blocking(move || {
        if check_pending && cid.is_none() {
            p.instance_store.require_no_pending_op(&id)?;
        }
        resolve_trusted_target(&p, &id, cid.as_deref())
    })
    .await
    .map_err(|err| DmcError::internal(format!("Resolve launch target task failed: {err}")))?
}

pub(super) async fn recover_saves_before_launch(
    root: PathBuf,
    db: &Arc<AppDb>,
    id: &str,
) -> DmcResult<()> {
    let (db, id) = (Arc::clone(db), id.to_owned());
    tokio::task::spawn_blocking(move || {
        crate::mc::saves::recover_save_restore_if_idle(&root, &db, &id)
    })
    .await
    .map_err(|err| DmcError::internal(format!("Save restore recovery task failed: {err}")))?
}
