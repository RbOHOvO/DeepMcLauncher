//! 在宿主机审批前绑定脚本父目录，并在同一目录内刷盘发布。

use std::io::Write;
use std::path::{Path, PathBuf};

use super::{export_launch_script, LaunchCommandSpec, ScriptPlatform};
use crate::security::Redactor;
use crate::storage::dir_handle::{BoundDir, BoundTarget};
use crate::{DmcError, DmcResult};

/// 已打开的脚本父目录、目录身份和单段脚本文件名。
pub struct BoundScriptTarget(BoundTarget);

impl BoundScriptTarget {
    /// 解析用于显示的规范父路径，随后以拒绝链接的方式绑定实际目录。
    pub fn bind(path: &Path) -> DmcResult<Self> {
        let name = path
            .file_name()
            .ok_or_else(|| DmcError::invalid_params("Missing launch script filename"))?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        let target = BoundDir::open(&parent)?.file(Path::new(name))?;
        target.open()?;
        Ok(Self(target))
    }

    /// 返回供人类审批使用的规范脚本路径。
    pub fn path(&self) -> PathBuf {
        self.0.path()
    }
}

/// 通过审批时绑定的目录原子替换脚本，Unix POSIX 脚本使用 `0755`。
pub fn write_launch_script_bound(
    target: &BoundScriptTarget,
    spec: &LaunchCommandSpec,
    platform: ScriptPlatform,
    redactor: &Redactor,
) -> DmcResult<()> {
    let contents = export_launch_script(spec, platform, redactor)?;
    target.0.replace(|file| {
        file.write_all(contents.as_bytes())?;
        #[cfg(unix)]
        if platform == ScriptPlatform::PosixSh {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    })
}

/// 绑定目标父目录并原子落盘启动脚本。
pub fn write_launch_script_file(
    path: &Path,
    spec: &LaunchCommandSpec,
    platform: ScriptPlatform,
    redactor: &Redactor,
) -> DmcResult<()> {
    write_launch_script_bound(&BoundScriptTarget::bind(path)?, spec, platform, redactor)
}
