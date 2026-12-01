//! 实例快照、回收区、沙盒文件与存档保护的应用入口。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{m2_content::m2_blocking, AppCore};
use crate::content::Mutation;
use crate::error::{DmcError, DmcResult};
use crate::mc::saves::{recover_pending_save_restore, recover_save_restore_if_idle, scan_saves};
use crate::mc::{
    backup_save, delete_save, export_launch_script, resolve_instance_subdir, restore_save,
    InstanceSubdirKind, LaunchCommandSpec, SaveBackupRecord, SaveRestoreOutcome, SaveSummary,
    ScriptPlatform,
};
use crate::storage::dir_handle::BoundDir;
use crate::storage::{
    PendingOpRecoveryOutcome, RollbackPreflight, SnapshotManager, SnapshotManifest,
    SnapshotSummary, TrashStore,
};

#[path = "m2_storage_io.rs"]
mod io;

use io::{instance_backup, legacy_pending_snapshot};

impl AppCore {
    /// 获取与应用数据根和数据库绑定的回收区。
    pub fn trash_store(&self) -> DmcResult<TrashStore> {
        Ok(TrashStore::new(
            self.paths()?.clone(),
            Arc::clone(self.db()?),
        ))
    }

    /// 获取复用应用下载器与状态数据库的快照管理器。
    pub fn snapshot_manager(&self) -> SnapshotManager {
        match self.db() {
            Ok(db) => {
                SnapshotManager::with_downloader_and_db(self.downloader.clone(), Arc::clone(db))
            }
            Err(_) => SnapshotManager::with_downloader(self.downloader.clone()),
        }
    }

    /// 返回指定实例快照中一个文件的原始 SHA-256。
    pub async fn snapshot_entry_fingerprint(
        &self,
        instance_id: &str,
        snapshot_id: &str,
        rel_path: &str,
    ) -> DmcResult<Option<String>> {
        let (core, manager) = (self.clone(), self.snapshot_manager());
        let (instance, snapshot, rel) = (
            instance_id.to_owned(),
            snapshot_id.to_owned(),
            rel_path.to_owned(),
        );
        m2_blocking(move || {
            let root = core.m2_root(&instance)?;
            manager.snapshot_entry_fingerprint(&root, &instance, &snapshot, &rel)
        })
        .await
    }

    /// 将指定会话中显式引用的产物复制到分叉会话。
    pub async fn clone_artifacts_for_fork(
        &self,
        from_session_id: &str,
        to_session_id: &str,
        artifact_ids: &[String],
    ) -> DmcResult<Vec<String>> {
        let store = self.artifact_store()?;
        let (from, to, ids) = (
            from_session_id.to_owned(),
            to_session_id.to_owned(),
            artifact_ids.to_vec(),
        );
        m2_blocking(move || store.clone_artifacts_for_fork(&from, &to, &ids)).await
    }

    /// 按时间降序列出实例的轻快照。
    pub async fn list_instance_snapshots(
        &self,
        instance_id: &str,
    ) -> DmcResult<Vec<SnapshotSummary>> {
        let (core, manager, id) = (
            self.clone(),
            self.snapshot_manager(),
            instance_id.to_owned(),
        );
        m2_blocking(move || manager.list_snapshots(&core.m2_root(&id)?)).await
    }

    /// 在写锁中以当前实例修订号创建手动快照。
    pub async fn create_instance_snapshot(&self, instance_id: &str) -> DmcResult<SnapshotManifest> {
        let store = self.persistent()?.instance_store.clone();
        self.with_m2_write(instance_id, move |ctx| {
            let config = store.load_instance(ctx.id)?;
            ctx.snapshots.create_snapshot(
                ctx.root,
                config.mutation_rev,
                "manual_snapshot",
                &Default::default(),
            )
        })
        .await
    }

    /// 在实例写锁中安全删除单份历史轻快照（不影响正式存档、模组与运行中版本）。
    pub async fn delete_instance_snapshot(
        &self,
        instance_id: &str,
        snapshot_id: &str,
    ) -> DmcResult<()> {
        let id = snapshot_id.to_owned();
        self.with_m2_write(instance_id, move |ctx| {
            ctx.snapshots.delete_snapshot(ctx.root, &id)
        })
        .await
    }

    /// 预检快照所需的本地文件、回收副本和远端来源。
    pub async fn preflight_instance_rollback(
        &self,
        instance_id: &str,
        snapshot_id: &str,
    ) -> DmcResult<RollbackPreflight> {
        let (core, trash, manager) = (self.clone(), self.trash_store()?, self.snapshot_manager());
        let (instance, id) = (instance_id.to_owned(), snapshot_id.to_owned());
        m2_blocking(move || manager.preflight_rollback(&core.m2_root(&instance)?, &id, &trash))
            .await
    }

    /// 预检并恢复中断写入，兼容 Wave 1 的实例配置日志。
    pub async fn recover_instance_pending_op(
        &self,
        instance_id: &str,
    ) -> DmcResult<PendingOpRecoveryOutcome> {
        let root = self.m2_root_async(instance_id).await?;
        let legacy = {
            let guard = self
                .instance_locks
                .acquire_for_write(instance_id, self.db()?)
                .await?;
            let root = root.clone();
            m2_blocking(move || {
                let _guard = guard;
                recover_pending_save_restore(&root)?;
                legacy_pending_snapshot(&root)
            })
            .await?
        };
        if let Some(snapshot_id) = legacy {
            if self.recover_instance_config(instance_id).await? {
                return Ok(PendingOpRecoveryOutcome::Recovered {
                    snapshot_id,
                    restored_files: 1,
                    removed_new_files: 0,
                });
            }
            return Ok(PendingOpRecoveryOutcome::NoPendingOp);
        }
        self.snapshot_manager()
            .recover_pending_op(&root, &self.trash_store()?)
            .await
    }

    /// 列出实例内的真实存档目录（仅在实例锁内完成待恢复存档检查，释放锁后再执行只读目录遍历）。
    pub async fn list_instance_saves(&self, instance_id: &str) -> DmcResult<Vec<SaveSummary>> {
        crate::storage::validate_id(instance_id)?;
        let guard = self
            .instance_locks
            .acquire_scoped(instance_id, self.db()?)
            .await?;
        let (core, db, instance_id) =
            (self.clone(), Arc::clone(self.db()?), instance_id.to_owned());
        m2_blocking(move || {
            let root = {
                let _guard = guard;
                let root = core.m2_root(&instance_id)?;
                recover_save_restore_if_idle(&root, &db, &instance_id)?;
                root
            };
            scan_saves(&root)
        })
        .await
    }

    /// 纯只读列出实例存档（不触发 `recover_save_restore_if_idle` 写盘恢复，供 AI 规划只读模式调用）。
    pub async fn list_instance_saves_readonly(
        &self,
        instance_id: &str,
    ) -> DmcResult<Vec<SaveSummary>> {
        crate::storage::validate_id(instance_id)?;
        let core = self.clone();
        let instance_id = instance_id.to_owned();
        m2_blocking(move || {
            let root = core.m2_root(&instance_id)?;
            scan_saves(&root)
        })
        .await
    }

    /// 锁内备份存档到当前实例的私有备份区。
    pub async fn backup_instance_save(
        &self,
        instance_id: &str,
        save: &str,
    ) -> DmcResult<SaveBackupRecord> {
        let save = save.to_owned();
        self.with_m2_write(instance_id, move |ctx| backup_save(ctx.root, &save, None))
            .await
    }

    /// 锁内从当前实例自己的备份区还原存档，覆盖前由存档模块备份原存档。
    pub async fn restore_instance_save(
        &self,
        instance_id: &str,
        backup_zip_path: &Path,
        target_save_name: &str,
    ) -> DmcResult<SaveRestoreOutcome> {
        let backup = backup_zip_path.to_owned();
        let target = target_save_name.to_owned();
        self.with_m2_write(instance_id, move |ctx| {
            let backup = instance_backup(ctx.root, &backup)?;
            restore_save(ctx.root, &backup, &target)
        })
        .await
    }

    /// 仅在桌面传入有效 L3 审批时，在实例写锁内删除正式存档。
    pub async fn delete_instance_save(
        &self,
        instance_id: &str,
        save: &str,
        l3_approved: bool,
    ) -> DmcResult<()> {
        if !l3_approved {
            return Err(DmcError::gui_not_connected(
                "Deleting a formal save requires L3 desktop approval",
            ));
        }
        let save = save.to_owned();
        self.with_m2_write(instance_id, move |ctx| {
            delete_save(ctx.root, &save, l3_approved)
        })
        .await
    }

    /// 定位实例根目录或一个受支持的实例子目录。
    pub fn resolve_instance_subdir(
        &self,
        instance_id: &str,
        kind: InstanceSubdirKind,
    ) -> DmcResult<PathBuf> {
        resolve_instance_subdir(&self.m2_root(instance_id)?, kind)
    }

    /// 在阻塞池异步定位实例根目录或标准子目录，避免阻塞 Tokio 工作线程。
    pub(crate) async fn resolve_instance_subdir_async(
        &self,
        instance_id: &str,
        kind: InstanceSubdirKind,
    ) -> DmcResult<PathBuf> {
        let (core, id) = (self.clone(), instance_id.to_owned());
        m2_blocking(move || core.resolve_instance_subdir(&id, kind)).await
    }

    /// 将已组装的启动规格脱敏后导出为指定平台的脚本。
    pub fn export_instance_launch_script(
        &self,
        spec: &LaunchCommandSpec,
        platform: ScriptPlatform,
    ) -> DmcResult<String> {
        export_launch_script(spec, platform, &self.redactor)
    }

    /// 持有正式实例写锁，在阻塞池中处理恢复并执行事务。
    pub(super) async fn with_m2_write<T: Send + 'static>(
        &self,
        id: &str,
        run: impl FnOnce(Mutation<'_>) -> DmcResult<T> + Send + 'static,
    ) -> DmcResult<T> {
        self.with_m2_write_bound(id, move |ctx, _| run(ctx)).await
    }

    pub(super) async fn with_m2_write_bound<T: Send + 'static>(
        &self,
        id: &str,
        run: impl FnOnce(Mutation<'_>, &BoundDir) -> DmcResult<T> + Send + 'static,
    ) -> DmcResult<T> {
        crate::storage::validate_id(id)?;
        let guard = self
            .instance_locks
            .acquire_for_write(id, self.db()?)
            .await?;
        let core = self.clone();
        let (id, snapshots, trash) = (id.to_owned(), self.snapshot_manager(), self.trash_store()?);
        m2_blocking(move || {
            let _guard = guard;
            let bound = core.m2_bound_root(&id)?;
            let root = bound.path();
            let persistence = core.persistent()?;
            persistence.instance_store.require_no_pending_op(&id)?;
            recover_pending_save_restore(root)?;
            run(
                Mutation {
                    root,
                    id: &id,
                    snapshots: &snapshots,
                    trash: &trash,
                    db: &persistence.db,
                },
                &bound,
            )
        })
        .await
    }
}

#[path = "../storage/snapshots_guard/app.rs"]
mod guarded_rollback;
