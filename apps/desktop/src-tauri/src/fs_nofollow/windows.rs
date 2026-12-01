//! Hold Windows ancestor handles and compare final paths to reject reparse-point traversal.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::{validate_direct_root, validate_single_segment, BoundOpenErr};

const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const SHARE_READ_WRITE: u32 = 3;
const SHARE_READ_WRITE_DELETE: u32 = 7;

#[derive(Debug)]
pub(crate) struct BoundDirChain {
    // Omit FILE_SHARE_DELETE on every directory so its name remains bound through the final check.
    dir_file: File,
    pub(crate) resolved_path: PathBuf,
    expected_final: PathBuf,
    _ancestors: Vec<File>,
}

pub(crate) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & 0x400 != 0 || meta.file_type().is_symlink()
}

pub(super) fn open_nofollow(path: &Path, mut options: OpenOptions) -> io::Result<File> {
    options
        .share_mode(SHARE_READ_WRITE_DELETE)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)
}

pub(crate) fn open_bound_dir_under_root(
    trusted_root: &Path,
    rel_segments: &[&str],
) -> Result<BoundDirChain, BoundOpenErr> {
    if rel_segments.is_empty() {
        validate_direct_root(trusted_root, "截图目录包含重解析点或不是目录。")?;
    }
    let mut cur_path = fs::canonicalize(trusted_root).map_err(|_| BoundOpenErr::NotFound)?;
    let mut cur_dir = open_directory(&cur_path).map_err(|_| BoundOpenErr::NotFound)?;
    let root_meta = cur_dir
        .metadata()
        .map_err(|_| BoundOpenErr::Invalid("无法核验数据根目录。"))?;
    if !root_meta.is_dir() || is_symlink_or_reparse(&root_meta) {
        return Err(BoundOpenErr::Invalid("数据根目录包含重解析点或无效。"));
    }
    let mut expected_final = final_handle_path(&cur_dir)?;
    let mut ancestors = Vec::with_capacity(rel_segments.len() + 1);
    for seg in rel_segments {
        let seg = validate_single_segment(seg).map_err(BoundOpenErr::Invalid)?;
        cur_path.push(seg);
        expected_final.push(seg);
        let next_dir = open_directory(&cur_path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                BoundOpenErr::NotFound
            } else {
                BoundOpenErr::Invalid("拒绝穿越重解析点或无法打开实例截图目录。")
            }
        })?;
        let next_meta = next_dir
            .metadata()
            .map_err(|_| BoundOpenErr::Invalid("无法核验实例子目录。"))?;
        if !next_meta.is_dir() || is_symlink_or_reparse(&next_meta) {
            return Err(BoundOpenErr::Invalid("实例截图路径包含重解析点或非目录。"));
        }
        ancestors.push(cur_dir);
        cur_dir = next_dir;
    }
    if final_handle_path(&cur_dir)? != expected_final {
        return Err(BoundOpenErr::Invalid("截图目录句柄最终路径不在沙盒内。"));
    }
    Ok(BoundDirChain {
        dir_file: cur_dir,
        resolved_path: cur_path,
        expected_final,
        _ancestors: ancestors,
    })
}

pub(crate) fn open_bound_file_under_root(
    trusted_root: &Path,
    rel_segments: &[&str],
    name: &str,
) -> Result<(File, u64), String> {
    let chain =
        open_bound_dir_under_root(trusted_root, rel_segments).map_err(BoundOpenErr::into_string)?;
    let mut options = OpenOptions::new();
    options.read(true);
    let file = open_nofollow(&chain.resolved_path.join(name), options).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            "截图文件不存在。".to_owned()
        } else {
            "拒绝读取链接或无法打开截图文件。".to_owned()
        }
    })?;
    let meta = file.metadata().map_err(|_| "无法读取截图文件属性。")?;
    if !meta.is_file() || is_symlink_or_reparse(&meta) {
        return Err("拒绝读取重解析点或非普通文件。".into());
    }
    if final_handle_path(&file).map_err(BoundOpenErr::into_string)?
        != chain.expected_final.join(name)
    {
        return Err("截图文件句柄最终路径越出实例沙盒。".into());
    }
    drop(chain);
    Ok((file, meta.len()))
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(path)
}

fn final_handle_path(file: &File) -> Result<PathBuf, BoundOpenErr> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(
            file: *mut std::ffi::c_void,
            path: *mut u16,
            chars: u32,
            flags: u32,
        ) -> u32;
    }

    let raw = file.as_raw_handle();
    // SAFETY: 传入空缓冲与长度 0 查询所需宽字符容量。
    let needed = unsafe { GetFinalPathNameByHandleW(raw, std::ptr::null_mut(), 0, 0) };
    if needed == 0 {
        return Err(BoundOpenErr::Invalid("无法解析文件句柄最终路径。"));
    }
    let mut buf = vec![0u16; needed as usize + 1];
    // SAFETY: `buf` 容量充足，返回不含末尾 NUL 的宽字符数。
    let written = unsafe { GetFinalPathNameByHandleW(raw, buf.as_mut_ptr(), buf.len() as u32, 0) };
    if written == 0 || (written as usize) >= buf.len() {
        return Err(BoundOpenErr::Invalid("解析文件句柄最终路径失败。"));
    }
    Ok(PathBuf::from(OsString::from_wide(&buf[..written as usize])))
}

impl BoundDirChain {
    pub(crate) fn verify_path(&self) -> io::Result<()> {
        let live = open_directory(&self.resolved_path)?;
        // Directory handles deny FILE_SHARE_DELETE, so the entry cannot be renamed or
        // replaced. Recheck the entire final path to also detect ancestor renames.
        let final_path = |file: &File| {
            final_handle_path(file).map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))
        };
        if final_path(&self.dir_file)? != self.expected_final
            || final_path(&live)? != self.expected_final
            || is_symlink_or_reparse(&live.metadata()?)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    pub(crate) fn open_log(&self, name: &str) -> io::Result<File> {
        super::windows_log::open_log(&self.dir_file, name)
    }

    pub(crate) fn visit_names(&self, mut visit: impl FnMut(&str)) -> io::Result<()> {
        self.verify_path()?;
        for entry in fs::read_dir(&self.resolved_path)? {
            if let Some(name) = entry?.file_name().to_str() {
                visit(name);
            }
        }
        Ok(())
    }

    pub(crate) fn entry_metadata(&self, name: &str) -> io::Result<fs::Metadata> {
        self.verify_path()?;
        fs::symlink_metadata(self.resolved_path.join(name))
    }

    pub(crate) fn unlink_file(&self, name: &str) -> io::Result<()> {
        self.verify_path()?;
        fs::remove_file(self.resolved_path.join(name))
    }
}
