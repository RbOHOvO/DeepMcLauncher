//! 新建/分叉日记的同目录临时写盘与排他原子发布，以及删除期写者互斥守卫。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use dmc_core::security::Redactor;
use dmc_core::storage::FsPaths;
use dmc_core::{DmcError, DmcResult};
use ulid::Ulid;

use crate::plugins::McpToolSnapshot;

use super::{
    now, session_path, DiaryEvent, SessionDiary, SessionScope, SESSION_CREATION_LOCK, WRITERS,
};

/// 删除会话日记期间在 `WRITERS` 集合中占位的排他守卫，阻止并发打开写者。
pub(crate) struct DiaryDeleteGuard {
    path: PathBuf,
}

impl Drop for DiaryDeleteGuard {
    fn drop(&mut self) {
        WRITERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.path);
    }
}

/// 若目标日记普通文件存在且当前无活跃写者，则登记删除排他锁；文件不存在返回 `Ok(None)`。
pub(crate) fn lock_path_for_delete(path: &Path) -> DmcResult<Option<DiaryDeleteGuard>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(DmcError::sandbox_violation("会话日记必须是普通文件"));
    }
    let canon = path.canonicalize()?;
    let mut writers = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
    if !writers.insert(canon.clone()) {
        return Err(DmcError::instance_busy(
            "会话日记已有活跃写者或正在清理中，请稍后再试。",
        ));
    }
    Ok(Some(DiaryDeleteGuard { path: canon }))
}

/// 先在同目录临时文件中完整写入并校验首行封面，刷盘后再排他原子发布最终文件名（P2-3）。
pub(crate) fn create_diary_atomically(
    paths: &FsPaths,
    session_id: &str,
    scope: SessionScope,
    redactor: &Redactor,
    mcp_tools: Option<McpToolSnapshot>,
    initial_context: Option<serde_json::Value>,
) -> DmcResult<SessionDiary> {
    let path = session_path(paths, &scope, session_id)?;
    let _creation = SESSION_CREATION_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if fs::symlink_metadata(&path).is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
    }
    let temp = path.with_file_name(format!(".create-{}.tmp", Ulid::new()));
    let mut staged = SessionDiary::create_at(&temp, redactor)?;
    let lines = if initial_context.is_some() { 2 } else { 1 };
    let result = (|| {
        let (_, cover) = staged.append_record(&DiaryEvent::SessionMeta {
            session_id: session_id.to_owned(),
            scope: scope.clone(),
            forked_from: None,
            mcp_tools,
            created_at: now(),
        })?;
        match serde_json::from_value::<DiaryEvent>(cover)? {
            DiaryEvent::SessionMeta {
                session_id: actual_id,
                scope: actual_scope,
                ..
            } if actual_id == session_id && actual_scope == scope => {}
            _ => {
                return Err(DmcError::invalid_params(
                    "会话封面命中脱敏字典后标识失真，拒绝发布损坏日记",
                ));
            }
        }
        if let Some(snapshot) = initial_context {
            staged.append(&DiaryEvent::SessionContext { snapshot })?;
        }
        staged.file().sync_all()?;
        Ok::<_, DmcError>(())
    })();
    drop(staged);
    let result = result.and_then(|()| publish_new_diary_file(&temp, &path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;
    let mut diary = SessionDiary::open(&path, redactor, false)?;
    diary.resume_at(lines, false)?;
    diary.consume_through(diary.offsets().1);
    Ok(diary)
}

#[cfg(unix)]
pub(crate) fn publish_new_diary_file(from: &Path, to: &Path) -> DmcResult<()> {
    use std::ffi::{c_char, c_int, CString};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        #[cfg_attr(target_os = "linux", link_name = "renameat2")]
        #[cfg_attr(target_os = "macos", link_name = "renameatx_np")]
        fn exclusive_rename(
            olddirfd: c_int,
            oldpath: *const c_char,
            newdirfd: c_int,
            newpath: *const c_char,
            flags: u32,
        ) -> c_int;
    }

    let parent = to
        .parent()
        .filter(|p| from.parent() == Some(*p))
        .ok_or_else(|| DmcError::invalid_params("日记原子发布需要位于同一父目录"))?;
    let from_name = from
        .file_name()
        .ok_or_else(|| DmcError::invalid_params("缺少临时日记文件名"))?;
    let to_name = to
        .file_name()
        .ok_or_else(|| DmcError::invalid_params("缺少目标日记文件名"))?;
    let c_from = CString::new(from_name.as_bytes())
        .map_err(|_| DmcError::invalid_params("临时日记文件名包含空字节"))?;
    let c_to = CString::new(to_name.as_bytes())
        .map_err(|_| DmcError::invalid_params("目标日记文件名包含空字节"))?;
    let dir_file = fs::File::open(parent)?;
    #[cfg(target_os = "macos")]
    let flag: u32 = 4; // RENAME_EXCL
    #[cfg(target_os = "linux")]
    let flag: u32 = 1; // RENAME_NOREPLACE
                       // SAFETY: `dir_file` 为打开的有效父目录描述符，`c_from` 与 `c_to` 为以 NUL 结尾的单段文件名。
    let rc = unsafe {
        exclusive_rename(
            dir_file.as_raw_fd(),
            c_from.as_ptr(),
            dir_file.as_raw_fd(),
            c_to.as_ptr(),
            flag,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error().into());
    }
    dir_file.sync_all()?;
    Ok(())
}

#[cfg(windows)]
pub(crate) fn publish_new_diary_file(from: &Path, to: &Path) -> DmcResult<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }

    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: 两个 UTF-16 路径均以 NUL 结尾，未设置 MOVEFILE_REPLACE_EXISTING 保证排他发布。
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
