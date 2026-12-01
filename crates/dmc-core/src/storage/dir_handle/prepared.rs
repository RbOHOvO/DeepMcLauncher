//! 同卷预备文件在刷盘后复核正式文件指纹，再通过父目录句柄发布。

use std::fs::File;
use std::io;
use std::path::Path;

use ulid::Ulid;

use super::{BoundDir, BoundTarget};
use crate::storage::api_endpoint::digest_stream;
use crate::storage::metadata_dir::file_identity;
use crate::{DmcError, DmcResult};

/// 已刷盘的替换文件或待删除的目标。
pub(crate) struct PreparedChange {
    destination: BoundTarget,
    staged: Option<StagedFile>,
}

struct StagedFile {
    target: BoundTarget,
    file: File,
    size: u64,
    published: bool,
}

impl PreparedChange {
    /// 复制并校验写入内容；同一批暂存文件均位于实例私有目录内。
    pub(crate) fn replacement(
        stage: &BoundDir,
        destination: BoundTarget,
        source: impl io::Read,
        expected: &str,
    ) -> DmcResult<Self> {
        let file_name = format!(".apply-{}.tmp", Ulid::new());
        let target = stage.target(Path::new(&file_name), false)?;
        let file = target.create_new()?;
        let mut staged = StagedFile {
            target,
            file,
            size: 0,
            published: false,
        };
        let (sha, size) = digest_stream(source, &mut staged.file)?;
        if sha != expected {
            return Err(DmcError::hash_mismatch("暂存副本文件时内容已变更。"));
        }
        staged.file.sync_all()?;
        staged.size = size;
        Ok(Self {
            destination,
            staged: Some(staged),
        })
    }

    /// 绑定将要删除的正式文件。
    pub(crate) fn deletion(destination: BoundTarget) -> Self {
        Self {
            destination,
            staged: None,
        }
    }

    /// 返回同一个已刷盘暂存文件的实际字节数。
    pub(crate) fn size(&self) -> DmcResult<u64> {
        self.staged
            .as_ref()
            .map(|file| file.size)
            .ok_or_else(|| DmcError::internal("Missing staged config replacement"))
    }

    /// 重新读取目标指纹，核验后紧接着执行原子改名或删除。
    pub(crate) fn commit(&mut self, expected_old: &Option<String>) -> DmcResult<()> {
        let require_current = || {
            if self.destination.sha()? != *expected_old {
                return Err(DmcError::instance_busy("正式文件在副本发布前已变更。"));
            }
            Ok(())
        };
        if let Some(staged) = &mut self.staged {
            staged.target.rename_checked(
                &self.destination,
                Some(file_identity(&staged.file)?),
                require_current,
            )?;
            staged.published = true;
        } else {
            require_current()?;
            self.destination.unlink()?;
        }
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.published {
            let _ = self.target.unlink();
        }
    }
}
