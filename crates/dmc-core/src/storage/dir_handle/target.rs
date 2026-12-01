//! 通过已绑定父目录操作单个文件，在发布前复核目录与文件身份。

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use super::BoundDir;
use crate::storage::api_endpoint::{digest_stream, replace_stream};
use crate::storage::metadata_dir::file_identity;
use crate::storage::{pending_op, PendingOpJournal};
use crate::{DmcError, DmcResult, ErrorCode};

/// 普通文件的单段名称及已绑定父目录。
pub(crate) struct BoundTarget {
    pub(super) parent: BoundDir,
    pub(super) name: String,
}

impl BoundTarget {
    /// 返回用于审批与错误显示的绝对路径。
    pub(crate) fn path(&self) -> PathBuf {
        self.parent.path.join(&self.name)
    }

    /// 返回用于目标互斥的物理父目录标识及单段文件名。
    pub(crate) fn directory_identity_and_name(&self) -> ((u64, u64), &str) {
        (self.parent.identity, &self.name)
    }

    /// 在同一个绑定目录中定位另一个文件。
    pub(crate) fn sibling(&self, name: &Path) -> DmcResult<Self> {
        self.parent.target(name, false)
    }

    /// 在目标父目录下绑定专用暂存目录。
    pub(crate) fn staging_dir(&self, name: &str) -> DmcResult<BoundDir> {
        self.parent.verify()?;
        self.parent.child(name, true)
    }

    /// 在绑定目录内独占创建可读写的临时文件。
    pub(crate) fn create_new(&self) -> DmcResult<File> {
        self.parent.verify()?;
        self.parent.dir.create_temp(&self.name)
    }

    /// 以不跟随链接的方式打开普通文件，缺失时返回空值。
    pub(crate) fn open(&self) -> DmcResult<Option<(File, u64)>> {
        match self.parent.dir.open_file(&self.name) {
            Ok(file) => Ok(Some(file)),
            Err(err) if err.code == ErrorCode::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// 在绑定的实例元数据目录发布恢复日志。
    pub(crate) fn write_pending(&self, journal: &PendingOpJournal) -> DmcResult<()> {
        self.parent.verify()?;
        pending_op::write_pending_at(&self.parent.dir, journal)
    }

    /// 在字节预算内读取绑定的普通文件。
    pub(crate) fn read_bounded(&self, max_bytes: u64) -> DmcResult<Vec<u8>> {
        self.parent.dir.read_bounded(&self.name, max_bytes)
    }

    /// 从绑定目录读取当前文件的 SHA-256。
    pub(crate) fn sha(&self) -> DmcResult<Option<String>> {
        self.open()?
            .map(|(file, _)| digest_stream(file, io::sink()).map(|(sha, _)| sha))
            .transpose()
    }

    /// 在绑定目录内写入并刷盘独占临时文件，复核后原子替换。
    pub(crate) fn replace(&self, write: impl FnOnce(&mut File) -> DmcResult<()>) -> DmcResult<()> {
        self.parent.verify()?;
        self.open()?;
        replace_stream(&self.parent.dir, &self.path(), |file| {
            write(file)?;
            self.open()?;
            self.parent.verify()
        })
    }

    /// 复制并校验同一批源文件字节，然后才发布目标。
    pub(crate) fn copy_verified(&self, source: File, expected: &str) -> DmcResult<()> {
        self.replace(|output| {
            if digest_stream(source, output)?.0 != expected {
                return Err(DmcError::hash_mismatch("Staged file changed"));
            }
            Ok(())
        })
    }

    /// 在已验证的两个父目录句柄之间原子改名。
    pub(crate) fn rename_to(&self, dest: &Self) -> DmcResult<()> {
        self.rename_checked(dest, None, || Ok(()))
    }

    /// 重命名前确认名称仍指向已校验的源文件句柄。
    pub(crate) fn rename_verified(&self, dest: &Self, verified: &File) -> DmcResult<()> {
        self.rename_checked(dest, Some(file_identity(verified)?), || Ok(()))
    }

    pub(super) fn rename_checked(
        &self,
        dest: &Self,
        expected: Option<(u64, u64)>,
        before_rename: impl FnOnce() -> DmcResult<()>,
    ) -> DmcResult<()> {
        self.parent.verify()?;
        dest.parent.verify()?;
        dest.open()?;
        before_rename()?;
        let open_source = || {
            self.open()?
                .map(|(source, _)| source)
                .ok_or_else(|| DmcError::not_found("Bound rename source disappeared"))
        };
        if let Some(expected) = expected {
            #[cfg(unix)]
            return self.parent.dir.rename_verified(
                &self.name,
                &dest.parent.dir,
                &dest.name,
                expected,
            );
            #[cfg(windows)]
            {
                // Windows 的文件身份取自打开的句柄，检查与改名期间保持句柄存活。
                let source = self.parent.dir.open_staged_file(&self.name)?;
                if file_identity(&source)? != expected {
                    return Err(DmcError::conflict(
                        "Staged file identity changed before publication",
                    ));
                }
                return self
                    .parent
                    .dir
                    .rename_to(&self.name, &dest.parent.dir, &dest.name);
            }
        }
        open_source()?;
        self.parent
            .dir
            .rename_to(&self.name, &dest.parent.dir, &dest.name)
    }

    /// 通过已绑定父目录移除文件。
    pub(crate) fn unlink(&self) -> DmcResult<()> {
        self.parent.verify()?;
        self.parent.dir.unlink(&self.name)
    }
}
