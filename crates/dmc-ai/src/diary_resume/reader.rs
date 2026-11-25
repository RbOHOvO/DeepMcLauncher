//! 核对日记文件身份，逐行校验封面与数据，并从完整记录边界增量读取。

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use dmc_core::{DmcError, DmcResult};

use super::ResumedSession;
use crate::diary::{DiaryEvent, DISCARDED_TAIL};

/// 校验完整行并立即交付事件，返回已提交字节数与末尾半行标记。
pub(super) fn scan(
    input: impl Read,
    mut seq: usize,
    mut visit: impl FnMut(DiaryEvent),
) -> DmcResult<(u64, bool)> {
    let mut reader = BufReader::new(input);
    let mut bytes = Vec::new();
    let mut committed = 0;
    let torn_tail = loop {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break false;
        }
        if !bytes.ends_with(b"\n") {
            break true;
        }
        committed += bytes.len() as u64;
        if !bytes.ends_with(DISCARDED_TAIL) {
            let event = serde_json::from_slice(&bytes)
                .map_err(|_| DmcError::invalid_params("已提交的会话日记行损坏"))?;
            if matches!(event, DiaryEvent::SessionMeta { .. }) != (seq == 0) {
                return Err(DmcError::invalid_params("异常的会话封面位置"));
            }
            visit(event);
            seq += 1;
        }
    };
    if seq == 0 {
        return Err(DmcError::invalid_params("会话封面缺失"));
    }
    Ok((committed, torn_tail))
}

/// 还原全部已提交事件及尾部半行状态。
pub(super) fn read(input: impl Read) -> DmcResult<(Vec<DiaryEvent>, bool)> {
    let mut events = Vec::new();
    let (_, torn) = scan(input, 0, |event| events.push(event))?;
    Ok((events, torn))
}

impl ResumedSession {
    /// 在单写者锁内仅解析新增记录；异常替换或截断时完整核验并拒绝沿用旧写者。
    pub(crate) fn refresh_events(&mut self) -> DmcResult<u64> {
        let mut file = open_regular(self.diary.path())?;
        let actual_len = file.metadata()?.len();
        let (offset, expected_len) = self.diary.offsets();
        let same_file = identity(&file)? == identity(self.diary.file())?;
        if !same_file || actual_len != expected_len || actual_len < offset {
            let (verified, torn) = read((&file).take(actual_len))?;
            // 只有相同句柄、已消费的完整前缀及闭合的追加批次可以接续。
            let checkpoint = verified
                .iter()
                .rposition(|e| matches!(e, DiaryEvent::Compaction { .. }));
            if same_file
                && offset == expected_len
                && actual_len > offset
                && file.metadata()?.len() == actual_len
                && verified.starts_with(&self.events)
                && super::interruptions(&verified[checkpoint.map_or(0, |i| i + 1)..])?.is_empty()
            {
                self.diary
                    .accept_verified_append(actual_len, verified.len(), torn)?;
                self.events = verified;
                self.compaction_index = checkpoint;
                return Ok(actual_len);
            }
            return Err(DmcError::conflict("会话日记被外部修改，请重新打开会话"));
        }
        file.seek(SeekFrom::Start(offset))?;
        let start = self.events.len();
        let remaining = actual_len - offset;
        let result = scan(file.take(remaining), start, |event| self.events.push(event));
        let (consumed, _) = match result {
            Ok(boundary) if boundary == (remaining, false) => boundary,
            Ok(_) => {
                self.events.truncate(start);
                read(open_regular(self.diary.path())?)?;
                return Err(DmcError::conflict("会话日记在读取期间发生变化"));
            }
            Err(error) => {
                self.events.truncate(start);
                return Err(error);
            }
        };
        if let Some(index) = self.events[start..]
            .iter()
            .rposition(|event| matches!(event, DiaryEvent::Compaction { .. }))
        {
            self.compaction_index = Some(start + index);
        }
        self.diary.consume_through(offset + consumed);
        Ok(consumed)
    }
}

/// 打开规范路径的普通文件，拒绝列表中的链接及别名。
pub(super) fn open_regular(path: &Path) -> DmcResult<File> {
    if !fs::symlink_metadata(path)?.is_file() || path.canonicalize()? != path {
        return Err(DmcError::sandbox_violation("会话路径包含链接别名"));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT 禁止打开符号链接的目标。
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(DmcError::sandbox_violation("会话日记必须是普通文件"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let current = fs::symlink_metadata(path)?;
        if (current.dev(), current.ino()) != identity(&file)? || path.canonicalize()? != path {
            return Err(DmcError::sandbox_violation("会话日记路径已变化"));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if file.metadata()?.file_attributes() & 0x400 != 0 {
            return Err(DmcError::sandbox_violation("会话日记包含重解析点"));
        }
    }
    Ok(file)
}

/// 获取打开句柄在卷上的唯一身份。
#[cfg(unix)]
pub(super) fn identity(file: &File) -> DmcResult<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

/// 获取 Windows 卷序列号与文件索引，识别同名等长替换。
#[cfg(windows)]
pub(super) fn identity(file: &File) -> DmcResult<(u64, u64)> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Default)]
    struct HandleInfo {
        attributes: u32,
        times: [[u32; 2]; 3],
        volume: u32,
        size: [u32; 2],
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(handle: *mut c_void, info: *mut HandleInfo) -> i32;
    }
    let mut info = HandleInfo::default();
    // SAFETY: 句柄在调用期间存活，输出缓冲区的 C 布局对应 BY_HANDLE_FILE_INFORMATION。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok((
        info.volume.into(),
        (u64::from(info.index_high) << 32) | u64::from(info.index_low),
    ))
}
