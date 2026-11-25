//! 实例快照、回收区、沙盒文件与存档保护的应用入口。

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{m2_content::m2_blocking, AppCore};
use crate::content::{checked_path, existing_sha, Change, Mutation, Replacement};
use crate::error::{DmcError, DmcResult};
use crate::mc::{
    backup_save, delete_save, export_launch_script, list_saves, resolve_instance_subdir,
    restore_save, InstanceSubdirKind, LaunchCommandSpec, SaveBackupRecord, SaveRestoreOutcome,
    SaveSummary, ScriptPlatform,
};
use crate::security::{resolve_in_sandbox, RedactionExit};
use crate::storage::{
    compute_toml_fingerprint, PendingOpJournal, PendingOpRecoveryOutcome, RollbackPreflight,
    SnapshotManager, SnapshotManifest, SnapshotSummary, TrashStore, WorkspaceEntry,
    WorkspaceSearchHit, WorkspaceStore, WorkspaceWriteOutcome, WORKSPACE_MAX_TEXT_BYTES,
};
use crate::types::SandboxAccessMode;

impl AppCore {
    /// 获取与应用数据根和数据库绑定的回收区。
    pub fn trash_store(&self) -> DmcResult<TrashStore> {
        Ok(TrashStore::new(
            self.paths()?.clone(),
            Arc::clone(self.db()?),
        ))
    }

    /// 获取复用应用下载器的快照管理器。
    pub fn snapshot_manager(&self) -> SnapshotManager {
        SnapshotManager::with_downloader(self.downloader.clone())
    }

    /// 按时间降序列出实例的轻快照。
    pub async fn list_instance_snapshots(
        &self,
        instance_id: &str,
    ) -> DmcResult<Vec<SnapshotSummary>> {
        let root = self.m2_root(instance_id)?;
        let manager = self.snapshot_manager();
        m2_blocking(move || manager.list_snapshots(&root)).await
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

    /// 预检快照所需的本地文件、回收副本和远端来源。
    pub async fn preflight_instance_rollback(
        &self,
        instance_id: &str,
        snapshot_id: &str,
    ) -> DmcResult<RollbackPreflight> {
        let root = self.m2_root(instance_id)?;
        let trash = self.trash_store()?;
        let manager = self.snapshot_manager();
        let id = snapshot_id.to_owned();
        m2_blocking(move || manager.preflight_rollback(&root, &id, &trash)).await
    }

    /// 由快照管理器持实例写锁回滚，并按调用方选择处理缺失文件。
    pub async fn rollback_instance_snapshot(
        &self,
        instance_id: &str,
        snapshot_id: &str,
        skip_missing: bool,
    ) -> DmcResult<()> {
        let root = self.m2_root(instance_id)?;
        self.snapshot_manager()
            .rollback_snapshot(
                &root,
                instance_id,
                snapshot_id,
                &self.trash_store()?,
                skip_missing,
            )
            .await
    }

    /// 预检并恢复中断写入，兼容 Wave 1 的实例配置日志。
    pub async fn recover_instance_pending_op(
        &self,
        instance_id: &str,
    ) -> DmcResult<PendingOpRecoveryOutcome> {
        let root = self.m2_root(instance_id)?;
        if let Some(snapshot_id) = legacy_pending_snapshot(&root)? {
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

    /// 列出实例内的真实存档目录。
    pub async fn list_instance_saves(&self, instance_id: &str) -> DmcResult<Vec<SaveSummary>> {
        let root = self.m2_root(instance_id)?;
        m2_blocking(move || list_saves(&root)).await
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

    /// 将已组装的启动规格脱敏后导出为指定平台的脚本。
    pub fn export_instance_launch_script(
        &self,
        spec: &LaunchCommandSpec,
        platform: ScriptPlatform,
    ) -> DmcResult<String> {
        export_launch_script(spec, platform, &self.redactor)
    }

    /// 列出沙盒内允许访问的目录项。
    pub async fn workspace_list(&self, id: &str, rel_path: &str) -> DmcResult<Vec<WorkspaceEntry>> {
        let store = WorkspaceStore::new(self.m2_root(id)?);
        let rel_path = rel_path.to_owned();
        m2_blocking(move || store.list_dir(&rel_path)).await
    }

    /// 读取并脱敏返回沙盒中指定的文本行段。
    pub async fn workspace_read(
        &self,
        id: &str,
        rel_path: &str,
        offset_line: usize,
        limit_lines: usize,
        max_bytes: Option<u64>,
    ) -> DmcResult<String> {
        let store = WorkspaceStore::new(self.m2_root(id)?);
        let rel_path = rel_path.to_owned();
        let redactor = Arc::clone(&self.redactor);
        m2_blocking(move || {
            let text = store.read_text(&rel_path, offset_line, limit_lines, max_bytes)?;
            Ok(redactor.redact_for_exit(RedactionExit::ToolResult, &text))
        })
        .await
    }

    /// 在正式实例写事务中创建或替换沙盒文本，提交后推进修订号。
    pub async fn workspace_write(
        &self,
        id: &str,
        rel_path: &str,
        text: &str,
    ) -> DmcResult<WorkspaceWriteOutcome> {
        let (rel, bytes) = (rel_path.to_owned(), text.as_bytes().to_vec());
        self.with_m2_write(id, move |ctx| {
            let before = workspace_sha(ctx.root, &rel)?;
            workspace_replace(ctx, "workspace_write", rel, before, bytes)
        })
        .await
    }

    /// 在正式实例写事务中编辑唯一字面匹配，提交后推进修订号。
    pub async fn workspace_edit(
        &self,
        id: &str,
        rel_path: &str,
        old: &str,
        new: &str,
    ) -> DmcResult<WorkspaceWriteOutcome> {
        let (rel, old, new) = (rel_path.to_owned(), old.to_owned(), new.to_owned());
        self.with_m2_write(id, move |ctx| {
            let before = workspace_sha(ctx.root, &rel)?;
            let text = WorkspaceStore::new(ctx.root).read_text(&rel, 0, usize::MAX, None)?;
            if old.is_empty() || text.match_indices(&old).take(2).count() != 1 {
                return Err(DmcError::invalid_params(
                    "Expected exactly one matching text fragment",
                ));
            }
            if before.as_deref() != Some(&compute_toml_fingerprint(text.as_bytes())) {
                return Err(DmcError::instance_busy(
                    "Workspace text changed during edit preparation",
                ));
            }
            workspace_replace(
                ctx,
                "workspace_edit",
                rel,
                before,
                text.replacen(&old, &new, 1).into_bytes(),
            )
        })
        .await
    }

    /// 在正式实例写事务中删除一个沙盒文件，提交后推进修订号。
    pub async fn workspace_delete(&self, id: &str, rel_path: &str) -> DmcResult<()> {
        let rel = rel_path.to_owned();
        self.with_m2_write(id, move |ctx| {
            let old = workspace_sha(ctx.root, &rel)?;
            if old.is_none() {
                return Err(DmcError::not_found("Workspace file does not exist"));
            }
            ctx.commit(
                "workspace_delete",
                vec![Change {
                    rel,
                    old,
                    new: None,
                    remote: None,
                }],
            )?;
            Ok(())
        })
        .await
    }

    /// 在沙盒目录递归查找文本，并脱敏返回匹配行。
    pub async fn workspace_search(
        &self,
        id: &str,
        rel_path: &str,
        query: &str,
        case_insensitive: bool,
        max_files: usize,
        max_hits: usize,
    ) -> DmcResult<Vec<WorkspaceSearchHit>> {
        let store = WorkspaceStore::new(self.m2_root(id)?);
        let (rel, query) = (rel_path.to_owned(), query.to_owned());
        let redactor = Arc::clone(&self.redactor);
        m2_blocking(move || {
            let mut hits =
                store.search_text(&rel, &query, case_insensitive, max_files, max_hits)?;
            for hit in &mut hits {
                hit.text = redactor.redact_for_exit(RedactionExit::ToolResult, &hit.text);
            }
            Ok(hits)
        })
        .await
    }

    pub(super) async fn with_m2_write<T: Send + 'static>(
        &self,
        id: &str,
        run: impl FnOnce(Mutation<'_>) -> DmcResult<T> + Send + 'static,
    ) -> DmcResult<T> {
        let root = self.m2_root(id)?;
        let guard = self
            .instance_locks
            .acquire_for_write(id, self.db()?)
            .await?;
        let persistence = Arc::clone(self.persistent()?);
        let (id, snapshots, trash) = (id.to_owned(), self.snapshot_manager(), self.trash_store()?);
        m2_blocking(move || {
            let _guard = guard;
            persistence.instance_store.require_no_pending_op(&id)?;
            run(Mutation {
                root: &root,
                id: &id,
                snapshots: &snapshots,
                trash: &trash,
                db: &persistence.db,
            })
        })
        .await
    }
}

fn workspace_sha(root: &Path, rel: &str) -> DmcResult<Option<String>> {
    resolve_in_sandbox(root, rel, SandboxAccessMode::PlayerContent)?;
    existing_sha(root, rel)
}

fn workspace_replace(
    ctx: Mutation<'_>,
    kind: &str,
    rel: String,
    before: Option<String>,
    bytes: Vec<u8>,
) -> DmcResult<WorkspaceWriteOutcome> {
    if bytes.len() as u64 > WORKSPACE_MAX_TEXT_BYTES {
        return Err(DmcError::invalid_params(
            "Workspace content exceeds its text limit",
        ));
    }
    let after_sha256 = compute_toml_fingerprint(&bytes);
    ctx.commit(
        kind,
        vec![Change {
            rel,
            old: before.clone(),
            new: Some(Replacement::Bytes(bytes)),
            remote: None,
        }],
    )?;
    Ok(WorkspaceWriteOutcome {
        before_sha256: before,
        after_sha256,
    })
}

fn legacy_pending_snapshot(root: &Path) -> DmcResult<Option<String>> {
    let path = checked_path(root, ".dmc/pending_op.json")?;
    let mut bytes = Vec::new();
    match File::open(path) {
        Ok(file) => {
            file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    Ok(serde_json::from_slice::<PendingOpJournal>(&bytes)
        .ok()
        .filter(|log| log.op_kind == "save_instance_config")
        .map(|log| log.pre_snapshot_id))
}

fn instance_backup(root: &Path, input: &Path) -> DmcResult<PathBuf> {
    let name = input
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.ends_with(".zip") && !name.contains(['/', '\\']))
        .ok_or_else(|| DmcError::invalid_params("Invalid save backup filename"))?;
    let rel = format!(".dmc/save_backups/{name}");
    let path = resolve_in_sandbox(root, &rel, SandboxAccessMode::CoreInternal)?;
    let lexical = root.join(rel);
    if path != lexical || (input != Path::new(name) && input != lexical) {
        return Err(DmcError::sandbox_violation(
            "Backup must be in this instance's backup directory",
        ));
    }
    Ok(path)
}
