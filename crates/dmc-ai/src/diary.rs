//! 管理会话日记路径、单写者锁及逐条脱敏追加；每次追加都在返回前刷新。

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use dmc_core::security::{resolve_in_sandbox, Redactor};
use dmc_core::storage::{validate_id, FsPaths};
use dmc_core::{DmcError, DmcResult, SandboxAccessMode};
use serde_json::Value;

use crate::plugins::McpToolSnapshot;

mod events;
pub use events::*;

/// 定位会话文件，拒绝不合法的目录段与符号链接别名。
pub fn session_path(paths: &FsPaths, scope: &SessionScope, session_id: &str) -> DmcResult<PathBuf> {
    validate_id(session_id)?;
    let (root, relative) = match scope {
        SessionScope::Global => (
            &paths.app_dir,
            format!("global_sessions/{session_id}.jsonl"),
        ),
        SessionScope::Instance { instance_id } => {
            validate_id(instance_id)?;
            (
                &paths.data_root,
                format!("instances/{instance_id}/.dmc/sessions/{session_id}.jsonl"),
            )
        }
    };
    let physical = resolve_in_sandbox(root, &relative, SandboxAccessMode::CoreInternal)?;
    if root.canonicalize()?.join(relative) != physical {
        return Err(DmcError::sandbox_violation("会话路径包含链接别名"));
    }
    Ok(physical)
}

/// 串行化普通会话创建及分叉发布。
pub(crate) static SESSION_CREATION_LOCK: Mutex<()> = Mutex::new(());

static WRITERS: LazyLock<Mutex<BTreeSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// 单写者会话日记。进程内写者登记随句柄释放。
#[derive(Debug)]
pub struct SessionDiary {
    file: File,
    path: PathBuf,
    redactor: Redactor,
    line_buf: Vec<u8>,
    next_seq: u64,
    expected_len: u64,
    consumed: u64,
    write_failed: bool,
    stamp: Option<crate::presets::FileStamp>,
    pub(crate) history_revision: u64,
}

impl SessionDiary {
    /// 创建新会话并原子发布首行封面。已有文件或首行写入失败不会残留空文件。
    pub fn create(
        paths: &FsPaths,
        session_id: &str,
        scope: SessionScope,
        redactor: &Redactor,
    ) -> DmcResult<Self> {
        Self::create_with_tools(
            paths,
            session_id,
            scope,
            redactor,
            McpToolSnapshot {
                builtin_catalog_version: crate::tools::BuiltinCatalogVersion::V2,
                bindings: Vec::new(),
            },
        )
    }

    /// 将会话授权时的工具清单与首行封面一起原子发布，避免崩溃后重新授权。
    pub(crate) fn create_with_tools(
        paths: &FsPaths,
        session_id: &str,
        scope: SessionScope,
        redactor: &Redactor,
        snapshot: McpToolSnapshot,
    ) -> DmcResult<Self> {
        publish::create_diary_atomically(paths, session_id, scope, redactor, Some(snapshot), None)
    }

    /// 返回当前日记路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 脱敏并追加一个事件，立即刷新后返回逻辑序号。
    pub fn append(&mut self, event: &DiaryEvent) -> DmcResult<u64> {
        self.append_record(event).map(|(seq, _)| seq)
    }

    /// 返回实际落盘的脱敏记录，供分叉和恢复复用。
    pub(crate) fn append_record(&mut self, event: &DiaryEvent) -> DmcResult<(u64, Value)> {
        if self.write_failed {
            return Err(DmcError::internal("会话日记写入中断，请重新打开后恢复"));
        }
        if matches!(event, DiaryEvent::SessionMeta { .. }) != (self.next_seq == 0) {
            return Err(DmcError::invalid_params("会话封面只能出现在第一行"));
        }
        let record = redact_event(&self.redactor, event)?;
        self.line_buf.clear();
        serde_json::to_writer(&mut self.line_buf, &record)?;
        self.line_buf.push(b'\n');
        if self.next_seq == 0 && self.line_buf.len() > MAX_COVER_BYTES {
            return Err(DmcError::invalid_params("含工具清单的会话封面超过大小限制"));
        }
        let line = std::mem::take(&mut self.line_buf);
        let write_res = self.write_line(&line);
        if line.capacity() <= 64 * 1024 {
            self.line_buf = line;
        }
        write_res?;
        let seq = self.next_seq;
        self.next_seq += 1;
        Ok((seq, record))
    }

    /// 排他创建指定路径的会话日记。
    pub(crate) fn create_at(path: &Path, redactor: &Redactor) -> DmcResult<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        Self::open(path, redactor, true)
    }

    /// 打开日记并登记唯一写者。
    pub(crate) fn open(path: &Path, redactor: &Redactor, create: bool) -> DmcResult<Self> {
        if !create && !fs::symlink_metadata(path)?.is_file() {
            return Err(DmcError::sandbox_violation("会话日记必须是普通文件"));
        }
        let mut options = OpenOptions::new();
        options.read(true).append(true).create_new(create);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(path)?;
        let path = path.canonicalize()?;
        let mut writers = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
        let expected_len = file.metadata()?.len();
        if !writers.insert(path.clone()) {
            return Err(DmcError::instance_busy("会话日记已有写者"));
        }
        Ok(Self {
            expected_len,
            stamp: crate::presets::FileStamp::read(&file),
            history_revision: 0,
            consumed: 0,
            file,
            path,
            redactor: redactor.clone(),
            line_buf: Vec::new(),
            next_seq: 0,
            write_failed: false,
        })
    }

    /// 将日记已追加的关键状态同步到存储设备。
    pub(crate) fn sync_data(&self) -> DmcResult<()> {
        self.file.sync_data()?;
        Ok(())
    }

    /// 提供读取已登记日记句柄的入口。
    pub(crate) fn file(&mut self) -> &mut File {
        &mut self.file
    }

    /// 恢复日记序号，必要时封存末尾半行。
    pub(crate) fn resume_at(&mut self, seq: u64, torn_tail: bool) -> DmcResult<()> {
        self.next_seq = seq;
        if torn_tail {
            self.write_line(DISCARDED_TAIL)?;
        }
        Ok(())
    }

    /// 接纳核验完整前缀后的外部追加，恢复逻辑序号并封存半行。
    pub(crate) fn accept_verified_append(
        &mut self,
        len: u64,
        seq: usize,
        torn: bool,
    ) -> DmcResult<()> {
        self.expected_len = len;
        self.stamp = crate::presets::FileStamp::read(&self.file);
        self.resume_at(seq as u64, torn)?;
        self.consumed = self.expected_len;
        Ok(())
    }

    /// 返回活跃历史已读偏移和单写者预计长度。
    pub(crate) fn offsets(&self) -> (u64, u64) {
        (self.consumed, self.expected_len)
    }

    /// 记录已验证的完整行边界。
    pub(crate) fn consume_through(&mut self, offset: u64) {
        self.consumed = offset;
    }

    pub(crate) fn stamp_matches(&self, file: &File) -> bool {
        self.stamp.is_some() && self.stamp == crate::presets::FileStamp::read(file)
    }

    fn write_line(&mut self, bytes: &[u8]) -> io::Result<()> {
        let was_current = self.stamp_matches(&self.file);
        let result = self.file.write_all(bytes).and_then(|()| self.file.flush());
        self.write_failed = result.is_err();
        if result.is_ok() {
            self.expected_len += bytes.len() as u64;
            // An intervening external edit must still be visible after our next append.
            self.stamp = if was_current {
                crate::presets::FileStamp::read(&self.file)
            } else {
                None
            };
        }
        result
    }
}

impl Drop for SessionDiary {
    fn drop(&mut self) {
        WRITERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.path);
    }
}

/// 插件清单允许 4 MiB；工具绑定展开后可能更大。读写共用上限，防止发布无法恢复的封面。
pub(crate) const MAX_COVER_BYTES: usize = 16 * 1024 * 1024;

/// 封存半行所用的记录终止标记，合法 JSON 字符串不会包含该原始控制字符。
pub(crate) const DISCARDED_TAIL: &[u8] = b"\x1e\n";

/// 返回当前 Unix 毫秒时间。
pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

mod publish;
mod redaction;
pub(crate) use publish::{create_diary_atomically, lock_path_for_delete, publish_new_diary_file};
/// 按指定出口脱敏结构化 JSON。
pub(crate) use redaction::*;

#[cfg(test)]
mod cover_tests;
