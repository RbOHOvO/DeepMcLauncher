//! 按可信会话隔离脱敏工具产物，支持流式分页和有界保留。

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use super::metadata_dir::MetadataDir;
use super::paths::{ensure_tree, is_link};
use super::validate_id;
use super::workspace::BoundFile;
use crate::security::{RedactionExit, Redactor};
use crate::{DmcError, DmcResult, ErrorCode};

/// 工具结果达到此大小时可外置（10 KiB）。
pub const ARTIFACT_EXTERNALIZE_THRESHOLD_BYTES: usize = 10 * 1024;
/// 产物从写入起保留的秒数（7 天）。
pub const ARTIFACT_RETENTION_SECS: i64 = 7 * 24 * 3600;
/// 产物存储总容量上限（512 MiB）。
pub const ARTIFACT_MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// 单次 `artifact.read` 返回正文的字节上限（32 KiB，防超长行撑爆模型上下文或 OOM）。
pub const ARTIFACT_MAX_PAGE_BYTES: usize = 32 * 1024;
/// 单行保留的最大字节数（4 KiB，超出部分流式丢弃并追加截断标记）。
pub const ARTIFACT_MAX_LINE_BYTES: usize = 4 * 1024;
const TRUNCATED_SUFFIX: &str = "...[truncated]";
const SESSION_OWNER: &str = ".session-id";
const MAX_PAGE_LINES: usize = 500;
const PREVIEW_LINES: usize = 5;
const PREVIEW_CHARS: usize = 512;
static STORE_LOCK: Mutex<()> = Mutex::new(());

/// 数据根内的会话产物存储。
#[derive(Clone, Debug)]
pub struct ArtifactStore {
    root: PathBuf,
}

/// 已脱敏落盘产物的标识、大小与预览。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactSummary {
    /// 可用于同一会话分页读取的产物标识。
    pub artifact_id: String,
    /// 写入此产物的可信会话标识。
    pub session_id: String,
    /// 文件的总行数。
    pub total_lines: usize,
    /// 脱敏落盘后的字节数。
    pub total_bytes: u64,
    /// 开头若干行的有界脱敏预览。
    pub preview_lines: Vec<String>,
}

/// 外置产物的一页脱敏文本。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactPage {
    /// 产物标识。
    pub artifact_id: String,
    /// 从零开始的行偏移。
    pub offset_line: usize,
    /// 实际使用的行数上限。
    pub limit_lines: usize,
    /// 整个产物的总行数。
    pub total_lines: usize,
    /// 此页之后是否仍有内容。
    pub has_more: bool,
    /// 本页中的文本行。
    pub lines: Vec<String>,
}

impl ArtifactStore {
    /// 指向数据根下的 `cache/artifacts`，写入时按需创建目录。
    pub fn new(data_root: impl AsRef<Path>) -> Self {
        Self {
            root: (if data_root.as_ref().as_os_str().is_empty() {
                Path::new(".")
            } else {
                data_root.as_ref()
            })
            .join("cache/artifacts"),
        }
    }

    /// 逐行脱敏后原子写入指定会话，并返回原地生成的脱敏摘要。
    pub fn write_redacted_artifact(
        &self,
        session_id: &str,
        content: &str,
        redactor: &Redactor,
    ) -> DmcResult<ArtifactSummary> {
        let session_id = id(session_id)?;
        let _guard = lock()?;
        self.check_dirs(true)?;
        ensure_tree(self.data_root(), &["cache/artifacts"])?;
        let root = self.open_root()?;
        check_kind(&self.root.join(session_id), true, true)?;
        let session = root.ensure_child(session_id)?;
        check_kind(&self.root.join(session_id).join(SESSION_OWNER), false, true)?;
        if !session.has_file(SESSION_OWNER)? {
            session.replace(SESSION_OWNER, session_id.as_bytes())?;
        }
        check_owner(&session, session_id)?;
        let artifact_id = format!("art_{}", Ulid::new());
        let file = BoundFile::new(
            session,
            self.root
                .join(session_id)
                .join(format!("{artifact_id}.txt")),
        )?;
        let mut summary = ArtifactSummary {
            artifact_id,
            session_id: session_id.into(),
            total_lines: 0,
            total_bytes: 0,
            preview_lines: Vec::new(),
        };
        file.replace_stream(|output| {
            // 先匹配跨行登记的秘密，再按单行执行同一出口规则。
            let content = redactor.redact_for_exit(RedactionExit::ToolResult, content);
            for line in content.split_inclusive('\n') {
                let (line, suffix) = line
                    .strip_suffix('\n')
                    .map_or((line, ""), |line| (line, "\n"));
                let line = redactor.redact_for_exit(RedactionExit::ToolResult, line);
                let bytes = (line.len() + suffix.len()) as u64;
                if summary.total_bytes.saturating_add(bytes) > ARTIFACT_MAX_TOTAL_BYTES {
                    return Err(DmcError::invalid_params("单个产物超过存储容量上限。"));
                }
                output.write_all(line.as_bytes())?;
                output.write_all(suffix.as_bytes())?;
                if summary.total_lines < PREVIEW_LINES {
                    summary
                        .preview_lines
                        .push(line.chars().take(PREVIEW_CHARS).collect());
                }
                summary.total_lines += 1;
                summary.total_bytes += bytes;
            }
            Ok(())
        })?;
        Ok(summary)
    }

    /// 只读取可信会话下的指定产物，强制施加 500 行、单页 32 KiB 与单行 4 KiB 预算。
    pub fn read_artifact_page(
        &self,
        session_id: &str,
        artifact_id: &str,
        offset_line: usize,
        limit_lines: usize,
    ) -> DmcResult<ArtifactPage> {
        let session_id = id(session_id)?;
        let artifact_id = id(artifact_id)?;
        if !valid_artifact_id(artifact_id) {
            return Err(boundary_error());
        }
        let file = {
            let _guard = lock()?;
            self.open_artifact(session_id, artifact_id).map_err(|e| {
                if e.code == ErrorCode::NotFound {
                    boundary_error()
                } else {
                    e
                }
            })?
        };
        let limit_lines = limit_lines.min(MAX_PAGE_LINES);
        let end = offset_line.saturating_add(limit_lines);
        let mut page = ArtifactPage {
            artifact_id: artifact_id.into(),
            offset_line,
            limit_lines,
            total_lines: 0,
            has_more: false,
            lines: Vec::new(),
        };
        let (mut reader, mut buf) = (
            BufReader::new(file),
            Vec::with_capacity(ARTIFACT_MAX_LINE_BYTES + 1),
        );
        let (mut page_bytes, mut budget_full) = (0usize, false);
        while let Some(maybe_line) = read_bounded_line(
            &mut reader,
            (offset_line..end).contains(&page.total_lines) && !budget_full,
            &mut buf,
        )? {
            if let Some(text) = maybe_line {
                if !page.lines.is_empty()
                    && page_bytes.saturating_add(text.len()) > ARTIFACT_MAX_PAGE_BYTES
                {
                    budget_full = true;
                } else {
                    page_bytes = page_bytes.saturating_add(text.len());
                    budget_full = page_bytes >= ARTIFACT_MAX_PAGE_BYTES;
                    page.lines.push(text);
                }
            }
            page.total_lines += 1;
        }
        page.has_more = offset_line.saturating_add(page.lines.len()) < page.total_lines;
        Ok(page)
    }

    /// 清理超龄或超出总容量的产物，返回删除的文件数。
    pub fn cleanup_expired_and_oversize(&self, now_unix: i64) -> DmcResult<usize> {
        let _guard = lock()?;
        let root = match self.open_root() {
            Ok(root) => root,
            Err(err) if err.code == ErrorCode::NotFound => return Ok(0),
            Err(err) => return Err(err),
        };
        let mut artifacts = Vec::new();
        let mut total = 0_u64;
        for session in fs::read_dir(&self.root)? {
            let session = session?;
            let name = session.file_name();
            let Some(session_id) = name.to_str().filter(|s| id(s).is_ok()) else {
                continue;
            };
            if !listed_kind(&session, true)? {
                continue;
            }
            let dir = root.child(session_id)?;
            for entry in fs::read_dir(session.path())? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str().filter(|s| is_artifact_name(s)) else {
                    continue;
                };
                if !listed_kind(&entry, false)? {
                    continue;
                }
                let (file, bytes) = dir.open_file(name)?;
                let modified =
                    chrono::DateTime::<chrono::Utc>::from(file.metadata()?.modified()?).timestamp();
                total = total.saturating_add(bytes);
                artifacts.push((modified, session_id.to_owned(), name.to_owned(), bytes));
            }
        }
        artifacts.sort_unstable();
        let mut removed = 0;
        for (modified, session_id, name, bytes) in artifacts {
            if now_unix.saturating_sub(modified) > ARTIFACT_RETENTION_SECS
                || total > ARTIFACT_MAX_TOTAL_BYTES
            {
                root.child(&session_id)?.unlink(&name)?;
                total = total.saturating_sub(bytes);
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn data_root(&self) -> &Path {
        self.root
            .parent()
            .and_then(Path::parent)
            .expect("产物目录由数据根构造")
    }

    fn open_root(&self) -> DmcResult<Rc<MetadataDir>> {
        self.check_dirs(false)?;
        let data = Rc::new(MetadataDir::open(self.data_root())?);
        Ok(Rc::new(Rc::new(data.child("cache")?).child("artifacts")?))
    }

    fn check_dirs(&self, allow_missing: bool) -> DmcResult<()> {
        let data = self.data_root();
        [data, &data.join("cache"), &self.root]
            .into_iter()
            .try_for_each(|p| check_kind(p, true, allow_missing))
    }

    fn open_artifact(&self, session_id: &str, artifact_id: &str) -> DmcResult<File> {
        let root = self.open_root()?;
        let path = self.root.join(session_id);
        check_kind(&path, true, false)?;
        let session = root.child(session_id)?;
        check_kind(&path.join(SESSION_OWNER), false, false)?;
        check_owner(&session, session_id)?;
        let name = format!("{artifact_id}.txt");
        check_kind(&path.join(&name), false, false)?;
        let file = session.open_file(&name)?.0;
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&file.metadata()?) != 1 {
            return Err(boundary_error());
        }
        Ok(file)
    }
}

fn check_owner(session: &MetadataDir, session_id: &str) -> DmcResult<()> {
    (session.read_bounded(SESSION_OWNER, 128)? == session_id.as_bytes())
        .then_some(())
        .ok_or_else(boundary_error)
}

fn lock() -> DmcResult<MutexGuard<'static, ()>> {
    STORE_LOCK
        .lock()
        .map_err(|_| DmcError::internal("产物存储锁损坏。"))
}

fn id(value: &str) -> DmcResult<&str> {
    validate_id(value).map_err(|_| boundary_error())?;
    (!value.contains("..") && value.len() <= 128)
        .then_some(value)
        .ok_or_else(boundary_error)
}

fn boundary_error() -> DmcError {
    DmcError::sandbox_violation("产物路径不属于当前会话。")
}

fn is_artifact_name(file: &str) -> bool {
    file.strip_suffix(".txt").is_some_and(valid_artifact_id)
}

fn valid_artifact_id(id: &str) -> bool {
    id.strip_prefix("art_")
        .is_some_and(|s| Ulid::from_string(s).is_ok_and(|ulid| ulid.to_string() == s))
}

fn check_kind(path: &Path, dir: bool, allow_missing: bool) -> DmcResult<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if !is_link(&m) && m.is_dir() == dir && (dir || m.is_file()) => Ok(()),
        Ok(_) => Err(boundary_error()),
        Err(e) if allow_missing && e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn listed_kind(entry: &fs::DirEntry, dir: bool) -> DmcResult<bool> {
    let m = fs::symlink_metadata(entry.path())?;
    Ok(!is_link(&m) && if dir { m.is_dir() } else { m.is_file() })
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    capture: bool,
    buf: &mut Vec<u8>,
) -> DmcResult<Option<Option<String>>> {
    buf.clear();
    let (mut any, mut truncated) = (false, false);
    loop {
        let chunk = match reader.fill_buf() {
            Ok([]) if !any => return Ok(None),
            Ok([]) => break,
            Ok(chunk) => chunk,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        };
        any = true;
        let nl = chunk.iter().position(|&b| b == b'\n');
        let span = nl.unwrap_or(chunk.len());
        if capture && !truncated {
            let take = span.min((ARTIFACT_MAX_LINE_BYTES + 1).saturating_sub(buf.len()));
            buf.extend_from_slice(&chunk[..take]);
            truncated = buf.len() > ARTIFACT_MAX_LINE_BYTES;
        }
        let consumed = nl.map_or(chunk.len(), |i| i + 1);
        let done = nl.is_some();
        reader.consume(consumed);
        if done {
            break;
        }
    }
    if !capture {
        return Ok(Some(None));
    }
    let invalid = || DmcError::invalid_params("产物文本必须为 UTF-8。");
    if !truncated {
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        return Ok(Some(Some(
            std::str::from_utf8(buf).map_err(|_| invalid())?.to_owned(),
        )));
    }
    let head = &buf[..ARTIFACT_MAX_LINE_BYTES];
    let prefix = match std::str::from_utf8(head) {
        Ok(valid) => valid,
        Err(e) if e.error_len().is_none() => {
            std::str::from_utf8(&head[..e.valid_up_to()]).map_err(|_| invalid())?
        }
        Err(_) => return Err(invalid()),
    };
    Ok(Some(Some(format!("{prefix}{TRUNCATED_SUFFIX}"))))
}
