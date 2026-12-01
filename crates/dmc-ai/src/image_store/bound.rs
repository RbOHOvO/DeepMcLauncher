//! Hold the data root and descend one component at a time, including owner and attachment files.

use std::io::{self, Read};
use std::path::Path;

use dmc_core::{DmcError, DmcResult};

use crate::bound_io::BoundDir;

pub(crate) struct SessionDir(BoundDir);

impl SessionDir {
    pub(crate) fn open(data_root: &Path, id: &str, create: bool) -> DmcResult<Self> {
        dmc_core::storage::validate_id(id)?;
        if id.len() > 128 {
            return Err(DmcError::invalid_params("图片会话标识过长。"));
        }
        let mut dir = BoundDir::open(data_root)?;
        for name in ["cache", "artifacts", id] {
            dir = dir.child(name, create)?;
        }
        let dir = Self(dir);
        let marker = match dir.read(super::SESSION_OWNER, 128) {
            Err(e) if create && e.code == dmc_core::ErrorCode::NotFound => {
                dir.write_new(super::SESSION_OWNER, id.as_bytes())?;
                dir.read(super::SESSION_OWNER, 128)?
            }
            result => result?,
        };
        if marker != id.as_bytes() {
            return Err(DmcError::sandbox_violation("图片附件不属于当前会话。"));
        }
        Ok(dir)
    }

    /// Files are immutable. Their diary references are published only after sync succeeds.
    pub(super) fn write_new(&self, name: &str, bytes: &[u8]) -> DmcResult<bool> {
        self.0.publish_new(name, bytes).map_err(Into::into)
    }

    pub(crate) fn regular_file(&self, name: &str) -> DmcResult<std::fs::File> {
        let file = self.0.open_file(name).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                DmcError::not_found("图片附件不存在。")
            } else {
                DmcError::sandbox_violation("无法安全打开图片附件。")
            }
        })?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(DmcError::sandbox_violation("附件文件无效或超过大小上限。"));
        }
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
            return Err(DmcError::sandbox_violation("拒绝读取硬链接附件。"));
        }
        Ok(file)
    }

    pub(super) fn read(&self, name: &str, limit: usize) -> DmcResult<Vec<u8>> {
        let file = self.regular_file(name)?;
        let len = file.metadata()?.len();
        if len > limit as u64 {
            return Err(DmcError::sandbox_violation("附件文件超过大小上限。"));
        }
        let mut bytes = Vec::with_capacity(len as usize);
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(DmcError::sandbox_violation("附件文件超过大小上限。"));
        }
        Ok(bytes)
    }
}
