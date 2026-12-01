//! 持久记录存档覆盖并在崩溃后完成发布或恢复旧世界。

use std::io::{Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use ulid::Ulid;

use super::{is_directory, portable_component, save_relative, walk, SAVE_RESTORE_JOURNAL};
use crate::storage::{
    clone_io,
    dir_handle::{BoundDir, BoundTarget},
};
use crate::{DmcError, DmcResult, ErrorCode};

const STAGED: &str = ".restore-staging-";
const DISPLACED: &str = ".restore-previous-";
const MAX_JOURNAL_BYTES: u64 = 16 * 1024;

/// 已刷盘暂存目录以及覆盖时要保留的原目录名称。
#[derive(Serialize, Deserialize)]
pub(super) struct SaveRestoreJournal {
    world_name: String,
    displaced_name: String,
    /// ZIP 完整解压后的暂存目录名。
    pub(super) staged_name: String,
    phase: Phase,
}

#[derive(Serialize, Deserialize)]
enum Phase {
    Staging,
    Displacing,
    Published,
}

impl SaveRestoreJournal {
    /// 为新事务生成不与既有存档冲突的隐藏目录名。
    pub(super) fn new(world: &str, id: Ulid) -> Self {
        Self {
            world_name: world.to_owned(),
            staged_name: format!("{STAGED}{id}"),
            displaced_name: format!("{DISPLACED}{id}"),
            phase: Phase::Staging,
        }
    }

    fn validate(&self) -> DmcResult<()> {
        save_relative(&self.world_name)?;
        let pair = self
            .staged_name
            .strip_prefix(STAGED)
            .zip(self.displaced_name.strip_prefix(DISPLACED));
        if !pair.is_some_and(|(left, right)| left == right && Ulid::from_string(left).is_ok())
            || !portable_component(&self.staged_name)
            || !portable_component(&self.displaced_name)
        {
            return Err(DmcError::sandbox_violation(
                "Invalid save restore journal paths",
            ));
        }
        Ok(())
    }

    /// 在创建及解压暂存目录前持久化恢复日志。
    pub(super) fn begin(&self, root: &Path) -> DmcResult<BoundTarget> {
        let root = BoundDir::open(root)?;
        let journal = root
            .child(".dmc", true)?
            .file(Path::new(SAVE_RESTORE_JOURNAL))?;
        self.write(&journal)?;
        Ok(journal)
    }

    /// 暂存树刷盘后更新恢复阶段，再发布新世界或移开旧世界。
    pub(super) fn publish(
        mut self,
        saves: &Path,
        journal: &BoundTarget,
        overwrite: bool,
        extracting: &mut bool,
    ) -> DmcResult<()> {
        let parent = BoundDir::open(saves)?;
        if overwrite {
            check_displaceable(&parent.child(&self.world_name, false)?)?;
        }
        self.phase = Phase::Displacing;
        *extracting = false;
        self.write(journal)?;
        if overwrite {
            parent.publish_child(&self.world_name, &self.displaced_name)?;
        } else {
            parent.publish_child(&self.staged_name, &self.world_name)?;
        }
        finish(&parent, journal, self)
    }

    fn write(&self, journal: &BoundTarget) -> DmcResult<()> {
        journal.replace(|file| Ok(file.write_all(&serde_json::to_vec(self)?)?))
    }
}

// Cleanup walks only real files and directories. Check that same boundary while the
// live name and complete previous tree are still in place.
fn check_displaceable(world: &BoundDir) -> DmcResult<()> {
    use crate::storage::dir_handle::BoundChildKind;
    world.verify()?;
    let meta = world.path().metadata()?;
    if meta.permissions().readonly() || protected_entry(&meta) {
        return Err(DmcError::conflict("Read-only directory in live save"));
    }
    #[cfg(unix)]
    {
        use std::ffi::{c_char, c_int, CString};
        use std::os::unix::ffi::OsStrExt;
        unsafe extern "C" {
            fn access(path: *const c_char, mode: c_int) -> c_int;
        }
        let path = CString::new(world.path().as_os_str().as_bytes())
            .map_err(|_| DmcError::invalid_params("Invalid world directory"))?;
        // W_OK | X_OK: unlinking a child needs both write and search on its parent.
        if unsafe { access(path.as_ptr(), 3) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    for name in world.sorted_entry_names()? {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Test delete access/sharing before binding a directory handle that denies rename.
            std::fs::OpenOptions::new()
                .access_mode(0x0001_0000) // DELETE
                .share_mode(7)
                .custom_flags(0x0220_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
                .open(world.path().join(&name))?;
        }
        match world.open_child_entry(&name)? {
            BoundChildKind::Dir(child) => check_displaceable(&child)?,
            BoundChildKind::File(file, _) => {
                let meta = file.metadata()?;
                if (cfg!(windows) && meta.permissions().readonly()) || protected_entry(&meta) {
                    return Err(DmcError::conflict("Protected file in live save"));
                }
            }
            _ => {
                return Err(DmcError::sandbox_violation(
                    "Cannot displace save with a link, special or changing entry",
                ))
            }
        }
    }
    Ok(())
}

fn protected_entry(_meta: &std::fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        // User/system immutable and append-only flags also prohibit deletion.
        _meta.st_flags() & 0x0006_0006 != 0
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// 已有的存档覆盖日志必须在实例锁内恢复；无日志时此操作为空。
pub(crate) fn recover_pending_save_restore(root: &Path) -> DmcResult<()> {
    recover_checked(root, || Ok(()))
}

/// 持有实例锁且需要写入时，再核实没有正式实例正在运行。
pub(crate) fn recover_save_restore_if_idle(
    root: &Path,
    db: &crate::storage::AppDb,
    instance_id: &str,
) -> DmcResult<()> {
    recover_checked(root, || {
        db.require_shared_idle(instance_id, false)?;
        if !db.list_active_for_instance(instance_id)?.is_empty() {
            db.reconcile_active_runs()?;
            if !db.list_active_for_instance(instance_id)?.is_empty() {
                return Err(DmcError::instance_busy(
                    "Cannot recover a save while the instance is running",
                ));
            }
        }
        Ok(())
    })
}

fn recover_checked(root: &Path, before_write: impl FnOnce() -> DmcResult<()>) -> DmcResult<()> {
    let root = BoundDir::open(root)?;
    let meta = match root.child(".dmc", false) {
        Err(error) if error.code == ErrorCode::NotFound => return Ok(()),
        target => target?,
    };
    let journal = meta.file(Path::new(SAVE_RESTORE_JOURNAL))?;
    let Some((file, _)) = journal.open()? else {
        return Ok(());
    };
    let mut raw = Vec::new();
    file.take(MAX_JOURNAL_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_JOURNAL_BYTES {
        return Err(DmcError::invalid_params(
            "Save restore journal exceeds size limit",
        ));
    }
    let restore: SaveRestoreJournal = serde_json::from_slice(&raw)?;
    restore.validate()?;
    before_write()?;
    let saves = match root.child("saves", false) {
        Err(error)
            if error.code == ErrorCode::NotFound && matches!(restore.phase, Phase::Staging) =>
        {
            return journal.unlink();
        }
        result => result?,
    };
    finish(&saves, &journal, restore)
}

fn finish(
    saves: &BoundDir,
    journal: &BoundTarget,
    mut restore: SaveRestoreJournal,
) -> DmcResult<()> {
    if matches!(restore.phase, Phase::Staging) {
        saves.remove_dir_tree_bound(&restore.staged_name)?;
        return journal.unlink();
    }
    let target = saves.child_path(&restore.world_name);
    let staged = saves.child_path(&restore.staged_name);
    let displaced = saves.child_path(&restore.displaced_name);
    saves.verify()?;
    if !is_directory(&target)? {
        // 完整暂存树刷盘后才进入 Displacing 阶段。
        let source = if matches!(restore.phase, Phase::Displacing) && is_directory(&staged)? {
            &restore.staged_name
        } else if is_directory(&displaced)? {
            &restore.displaced_name
        } else {
            return Err(DmcError::not_found(
                "Neither staged nor displaced save is available",
            ));
        };
        saves.publish_child(source, &restore.world_name)?;
    }
    saves.sync()?;
    restore.phase = Phase::Published;
    restore.write(journal)?;
    for name in [&restore.staged_name, &restore.displaced_name] {
        saves.remove_dir_tree_bound(name)?;
    }
    saves.sync()?;
    journal.unlink()
}

/// 在进入覆盖阶段前将暂存目录树和父目录的名称全部刷盘。
pub(super) fn sync_staged(saves: &Path, staging: &Path) -> DmcResult<()> {
    let mut dirs = vec![staging.to_owned()];
    walk(staging, |path, meta| {
        if meta.is_dir() {
            dirs.push(path.to_owned());
        }
        Ok(())
    })?;
    for dir in dirs.iter().rev() {
        clone_io::sync_dir(dir)?;
    }
    clone_io::sync_dir(saves)
}
