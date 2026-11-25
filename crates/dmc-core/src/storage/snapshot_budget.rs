//! 轻快照配置白名单与 GNU tar 归档字节预算。

use std::io::{self, Write};
use std::path::Path;

use super::dir_handle::BoundDir;
use super::snapshots_io::MAX_CONFIG_BYTES;
use super::workspace::{open_target, scan_files, scan_files_bound};
use crate::{DmcError, DmcResult};

/// 每个快照必须包含的实例配置。
pub(super) const INSTANCE: &str = "instance.toml";
/// 快照配置所在的递归目录。
pub(super) const CONFIG_DIRS: &[&str] = &["config", "defaultconfigs", "kubejs"];
/// 快照配置中的独立文件。
pub(super) const CONFIG_FILES: &[&str] = &[INSTANCE, "options.txt", ".dmc/PROJECT.md"];
/// 未压缩 tar 的总字节上限，包括头、填充和结束块。
pub(super) const MAX_SNAPSHOT_UNCOMPRESSED_BYTES: u64 = 16 * 1024 * 1024;

/// 判断路径是否属于快照配置范围。
pub(crate) fn config_path(rel: &str) -> bool {
    CONFIG_FILES.contains(&rel)
        || rel.split_once('/').is_some_and(|(dir, rest)| {
            CONFIG_DIRS.contains(&dir)
                && rest
                    .split('/')
                    .all(|name| !matches!(name, "" | "." | "..") && !name.contains('\\'))
        })
}

/// 扫描正式实例内快照会收录的全部配置文件。
pub(crate) fn config_paths(root: &Path) -> DmcResult<Vec<String>> {
    scan_files(root, CONFIG_DIRS, CONFIG_FILES)
}

/// 通过已绑定实例目录句柄扫描快照会收录的全部配置文件，不按路径重开根目录。
pub(super) fn config_paths_bound(bound: &BoundDir) -> DmcResult<Vec<String>> {
    scan_files_bound(bound, CONFIG_DIRS, CONFIG_FILES)
}

/// 读取已绑定配置文件的实际大小。
pub(crate) fn config_size(root: &Path, rel: &str) -> DmcResult<u64> {
    open_target(root, rel)?
        .map(|(_, size)| size)
        .ok_or_else(|| DmcError::instance_busy("配置文件在归档预检期间已变更。"))
}

/// 构造快照写入与预算估算共用的文件头。
pub(super) fn config_header(size: u64) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_size(size);
    header.set_mode(0o600);
    header
}

/// 用同一 tar 编码器计数普通头、长文件名头和结束块，再加上文件的块对齐长度。
pub(crate) fn check_config_archive<'a>(
    files: impl IntoIterator<Item = (&'a str, u64)>,
) -> DmcResult<()> {
    let mut tar = tar::Builder::new(ByteCount::default());
    let mut data_bytes = 0_u64;
    for (path, size) in files {
        if size > MAX_CONFIG_BYTES {
            return Err(DmcError::invalid_params(
                "配置文件超过 4 MiB 轻快照单文件上限。",
            ));
        }
        tar.append_data(&mut config_header(size), path, io::empty())?;
        data_bytes += size.div_ceil(512) * 512;
    }
    if tar.into_inner()?.0 + data_bytes > MAX_SNAPSHOT_UNCOMPRESSED_BYTES {
        return Err(DmcError::invalid_params("配置归档超过 16 MiB 轻快照上限。"));
    }
    Ok(())
}

#[derive(Default)]
struct ByteCount(u64);

impl Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "snapshot_budget_tests.rs"]
mod tests;
