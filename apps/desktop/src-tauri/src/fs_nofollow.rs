//! Validate paths and open regular files or bound directories without following links.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
mod unix_stream;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_log;

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

pub(crate) use platform::{
    is_symlink_or_reparse, open_bound_dir_under_root, open_bound_file_under_root, BoundDirChain,
};

/// 校验单个非空目录/文件路径段（禁止 `.`、`..`、分隔符与控制字符）。
pub(crate) fn validate_single_segment(raw: &str) -> Result<&str, &'static str> {
    if raw.is_empty()
        || raw.len() > 255
        || raw == "."
        || raw == ".."
        || raw
            .chars()
            .any(|c| matches!(c, '/' | '\\') || c.is_control())
    {
        return Err("路径段无效。");
    }
    Ok(raw)
}

/// 创建并核验私有普通目录（Unix `0700`，拒绝链接或重解析点）。
pub(crate) fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    if !dir.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
    }
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || is_symlink_or_reparse(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "暂存目录不是受信任的普通目录",
        ));
    }
    Ok(())
}

/// 以禁止跟随符号链接/重解析点且防命名管道阻塞方式单次打开普通文件（Windows 兼容读写删共享）。
pub(crate) fn open_regular_nofollow(path: &Path) -> io::Result<(File, fs::Metadata)> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    open_regular_with_options(path, opts)
}

pub(crate) fn open_regular_with_options(
    path: &Path,
    opts: OpenOptions,
) -> io::Result<(File, fs::Metadata)> {
    let file = platform::open_nofollow(path, opts)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_symlink_or_reparse(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "目标不是普通文件",
        ));
    }
    Ok((file, meta))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoundOpenErr {
    NotFound,
    Invalid(&'static str),
}

impl BoundOpenErr {
    pub(crate) fn into_string(self) -> String {
        match self {
            Self::NotFound => "截图目录或文件不存在。".into(),
            Self::Invalid(msg) => msg.to_owned(),
        }
    }
}

/// A direct root lookup has no child step that could reject a linked directory.
fn validate_direct_root(root: &Path, invalid_root: &'static str) -> Result<(), BoundOpenErr> {
    let metadata = fs::symlink_metadata(root).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            BoundOpenErr::NotFound
        } else {
            BoundOpenErr::Invalid("无法读取目录属性。")
        }
    })?;
    if !metadata.is_dir() || is_symlink_or_reparse(&metadata) {
        return Err(BoundOpenErr::Invalid(invalid_root));
    }
    Ok(())
}
