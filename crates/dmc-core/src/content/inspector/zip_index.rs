//! 只读索引 JAR 中央目录，并为整棵嵌套树共享字节、条目和深度预算。

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::io::SeekFrom::{Current, End, Start};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zip::read::{ArchiveOffset, Config};
use zip::ZipArchive;

use crate::error::{DmcError, DmcResult};
use crate::traits::ReadOnlyZipIndex;
use crate::types::LoaderKind;

use super::InspectedJar;

/// 根 JAR 深度为零，最多向内扫描三层。
pub const MAX_JIJ_DEPTH: usize = 3;
/// 每棵 JAR 树最多读取的中央目录及解压数据字节数。
pub const MAX_TREE_READ_BYTES: u64 = 64 * 1024 * 1024;
/// 单个元数据描述文件最多可解压的字节数。
pub const MAX_DESCRIPTOR_BYTES: usize = 1024 * 1024;
/// 每棵 JAR 树最多扫描的中央目录条目数。
pub const MAX_TREE_ENTRIES: usize = 4_096;

/// JAR 树扫描上限。可降低各项数值，超出硬上限的配置自动截断。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct JarScanBudgetConfig {
    /// 最大嵌套深度。
    pub max_depth: usize,
    /// 树内累计字节上限。
    pub max_read_bytes: u64,
    /// 单个描述文件字节上限。
    pub max_descriptor_bytes: usize,
    /// 树内累计条目数上限。
    pub max_entries: usize,
}

impl Default for JarScanBudgetConfig {
    fn default() -> Self {
        Self {
            max_depth: MAX_JIJ_DEPTH,
            max_read_bytes: MAX_TREE_READ_BYTES,
            max_descriptor_bytes: MAX_DESCRIPTOR_BYTES,
            max_entries: MAX_TREE_ENTRIES,
        }
    }
}

/// 文件名、纳秒修改时间和文件大小。
pub(super) type FileFingerprint = (OsString, i128, u64);
/// 防止同名 JAR 或不同体检设置共用结果的缓存命名空间。
pub(super) type CacheScope = (PathBuf, LoaderKind, JarScanBudgetConfig);
type CachedRoots = HashMap<FileFingerprint, InspectedJar>;

/// 按模组目录、加载器和预算隔离的线程安全根 JAR 增量缓存。
#[derive(Default)]
pub struct InspectorCache {
    /// 已解析的根 JAR，按作用域与文件指纹查找。
    pub(super) roots: Mutex<HashMap<CacheScope, CachedRoots>>,
}
struct Remaining {
    bytes: u64,
    entries: usize,
}

/// 可克隆的根 JAR 扫描预算，克隆句柄共享同一组计数器。
#[derive(Clone)]
pub struct JarScanBudget {
    config: JarScanBudgetConfig,
    remaining: Arc<Mutex<Remaining>>,
}

impl JarScanBudget {
    /// 创建一棵独立 JAR 树的预算。
    pub fn new(config: JarScanBudgetConfig) -> Self {
        let bytes = config.max_read_bytes.min(MAX_TREE_READ_BYTES);
        let entries = config.max_entries.min(MAX_TREE_ENTRIES);
        Self {
            config,
            remaining: Arc::new(Mutex::new(Remaining { bytes, entries })),
        }
    }

    /// 检查当前递归层级是否在预算内。
    pub fn check_depth(&self, depth: usize) -> DmcResult<()> {
        if depth > self.config.max_depth.min(MAX_JIJ_DEPTH) {
            return Err(limit_error("嵌套深度"));
        }
        Ok(())
    }
}

fn limit_error(dimension: &str) -> DmcError {
    DmcError::invalid_params(format!("JAR_BUDGET_EXCEEDED：超出{dimension}上限"))
}

fn malformed_zip() -> DmcError {
    DmcError::invalid_params("ZIP 中央目录无效或数据损坏")
}

/// 通过归一化路径查找 ZIP 条目，按需在内存中解压描述文件或嵌套 JAR。
pub struct BudgetedZipIndex<R: Read + Seek> {
    archive: Mutex<ZipArchive<DirectoryReader<R>>>,
    entries: HashMap<String, usize>,
    budget: JarScanBudget,
}

impl<R: Read + Seek + Send> BudgetedZipIndex<R> {
    /// 预检 ZIP 中央目录大小与条目数后建立索引，并从共享预算中扣除它们。
    pub fn new(mut reader: R, budget: JarScanBudget) -> DmcResult<Self> {
        let mut remaining = budget.remaining.lock().unwrap();
        let directory = read_directory(&mut reader, &mut remaining)?;
        let archive_offset = ArchiveOffset::Known(directory.archive_offset);
        let end = directory.end;
        let progress = Arc::new(AtomicU64::new(directory.start));
        let reader = DirectoryReader {
            inner: reader,
            directory,
            progress: progress.clone(),
            pos: 0,
            phase: Phase::FooterSearch,
        };
        let archive = ZipArchive::with_config(Config { archive_offset }, reader)
            .map_err(|_| malformed_zip())?;
        if progress.swap(u64::MAX, Ordering::Relaxed) != end {
            return Err(malformed_zip());
        }
        let paths = archive.file_names().map(normalize_path);
        let mut entries = HashMap::new();
        for (index, path) in paths.enumerate() {
            if !path.ends_with('/') && entries.insert(path, index).is_some() {
                return Err(malformed_zip());
            }
        }
        drop(remaining);
        Ok(Self {
            archive: Mutex::new(archive),
            entries,
            budget,
        })
    }

    /// 读取相对路径指定的嵌套 JAR，并扣除树内共享解压字节预算。
    pub fn read_nested_jar_bytes(&self, nested_path: &str) -> DmcResult<Vec<u8>> {
        if nested_path.starts_with(['/', '\\'])
            || nested_path.contains([':', '\0'])
            || nested_path.split(['/', '\\']).any(|part| part == "..")
        {
            return Err(DmcError::invalid_params("嵌套 JAR 路径必须留在当前归档内"));
        }
        self.read_with_limit(nested_path, u64::MAX)
    }
    fn read_with_limit(&self, path: &str, entry_limit: u64) -> DmcResult<Vec<u8>> {
        let index = self
            .entries
            .get(&normalize_path(path))
            .ok_or_else(|| DmcError::not_found("ZIP 条目不存在"))?;
        let mut remaining = self.budget.remaining.lock().unwrap();
        let mut archive = self.archive.lock().unwrap();
        let entry = archive.by_index(*index).map_err(|_| malformed_zip())?;
        let declared = entry.size();
        let limit = remaining.bytes.min(entry_limit);
        let dimension = if limit == remaining.bytes {
            "树内累计字节"
        } else {
            "描述文件字节"
        };
        if declared > limit {
            return Err(limit_error(dimension));
        }
        let mut bytes = Vec::new();
        // 声明值已通过预算预检，多读取一个字节以探测实际长度不符。
        let read = entry.take(declared + 1).read_to_end(&mut bytes);
        let count = bytes.len() as u64;
        remaining.bytes = remaining.bytes.saturating_sub(count);
        if count > limit {
            return Err(limit_error(dimension));
        }
        if read.is_err() || count != declared {
            return Err(malformed_zip());
        }
        Ok(bytes)
    }
}

impl<R: Read + Seek + Send> ReadOnlyZipIndex for BudgetedZipIndex<R> {
    fn contains_entry(&self, entry_path: &str) -> bool {
        self.entries.contains_key(&normalize_path(entry_path))
    }
    fn read_entry_bytes(&self, entry_path: &str, max_bytes: usize) -> DmcResult<Vec<u8>> {
        let cap = MAX_DESCRIPTOR_BYTES.min(self.budget.config.max_descriptor_bytes);
        self.read_with_limit(entry_path, max_bytes.min(cap) as u64)
    }
    fn collect_top_level_packages(&self) -> Vec<String> {
        static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^([\w$]+(?:/[\w$]+){1,2})/").expect("有效的 Java 包名前缀表达式")
        });
        const EXCLUDED: &str =
            "META-INF/ net/minecraft/ com/mojang/ java/ javax/ jdk/ sun/ org/lwjgl/";
        let classes = self.entries.keys().filter(|name| name.ends_with(".class"));
        let mut packages = BTreeSet::new();
        for name in classes.filter(|name| !EXCLUDED.split_whitespace().any(|p| name.starts_with(p)))
        {
            if let Some(groups) = PREFIX.captures(name) {
                packages.insert(groups[1].replace('/', "."));
            }
        }
        packages.into_iter().collect()
    }
}

fn normalize_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    let mut rest = path.as_str();
    while let Some(next) = rest.strip_prefix('/').or_else(|| rest.strip_prefix("./")) {
        rest = next;
    }
    rest.to_owned()
}
const END_SIZE: usize = 22;

struct Directory {
    start: u64,
    end: u64,
    archive_offset: u64,
    footer: Vec<u8>,
}

fn read_directory(
    reader: &mut (impl Read + Seek),
    remaining: &mut Remaining,
) -> DmcResult<Directory> {
    let len = reader.seek(End(0))?;
    let tail_len = len.min((END_SIZE + u16::MAX as usize) as u64);
    let tail_start = reader.seek(Start(len - tail_len))?;
    let mut tail = vec![0; tail_len as usize];
    reader.read_exact(&mut tail)?;
    let end = tail.len().checked_sub(END_SIZE).ok_or_else(malformed_zip)?;
    let valid = |&at: &usize| {
        tail[at..].starts_with(b"PK\x05\x06\0\0\0\0")
            && usize::from(u16::from_le_bytes(field(&tail, at + 20))) == end - at
    };
    let index = (0..=end).rev().find(valid).ok_or_else(malformed_zip)?;
    let mut end = tail_start + index as u64;
    let mut footer = field::<END_SIZE>(&tail, index);
    let mut entries = u16::from_le_bytes(field(&footer, 10)) as u64;
    let mut size = u32::from_le_bytes(field(&footer, 12)) as u64;
    let mut offset = u32::from_le_bytes(field(&footer, 16)) as u64;
    let mut trailer = Vec::new();
    if entries == u16::MAX as u64 || offset == u32::MAX as u64 {
        let position = end.checked_sub(20).ok_or_else(malformed_zip)?;
        let locator = read_at::<20>(reader, position)?;
        if !locator.starts_with(b"PK\x06\x07") || u32::from_le_bytes(field(&locator, 16)) != 1 {
            return Err(malformed_zip());
        }
        let record_offset = u64::from_le_bytes(field(&locator, 8));
        let mut record = read_at::<56>(reader, record_offset)?;
        let record_size = u64::from_le_bytes(field(&record, 4));
        let actual_size = position
            .checked_sub(record_offset)
            .and_then(|size| size.checked_sub(12));
        if record_size < 44
            || !record.starts_with(b"PK\x06\x06")
            || actual_size != Some(record_size)
            || record[16..24] != [0; 8]
            || u64::from_le_bytes(field(&record, 24)) != u64::from_le_bytes(field(&record, 32))
        {
            return Err(malformed_zip());
        }

        entries = u64::from_le_bytes(field(&record, 32));
        size = u64::from_le_bytes(field(&record, 40));
        offset = u64::from_le_bytes(field(&record, 48));
        // 固定长度的尾记录快照隔离了预检后对 ZIP64 条目数或扩展区的改写。
        record[4..12].copy_from_slice(&44_u64.to_le_bytes());
        trailer.extend(record);
        trailer.extend(locator);
        end = record_offset;
    } else if u16::from_le_bytes(field(&footer, 8)) != entries as u16 {
        return Err(malformed_zip());
    }

    let start = end.checked_sub(size).ok_or_else(malformed_zip)?;
    let archive_offset = start.checked_sub(offset).ok_or_else(malformed_zip)?;
    if entries > remaining.entries as u64 {
        return Err(limit_error("树内累计条目"));
    }
    if size > remaining.bytes {
        return Err(limit_error("树内累计字节"));
    }
    remaining.bytes -= size;
    remaining.entries -= entries as usize;
    footer[20..].fill(0);
    trailer.extend(footer);
    Ok(Directory {
        start,
        end,
        archive_offset,
        footer: trailer,
    })
}

fn field<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    bytes[at..at + N].try_into().unwrap()
}
fn read_at<const N: usize>(reader: &mut (impl Read + Seek), at: u64) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    reader.seek(Start(at))?;
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

// 限制 zip 初始化时的读取位置，防止破损目录触发对未校验尾记录的回溯。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    FooterSearch,
    Footer,
    CentralProbe,
    Central,
}

struct DirectoryReader<R> {
    inner: R,
    directory: Directory,
    progress: Arc<AtomicU64>,
    pos: u64,
    phase: Phase,
}

impl<R: Read + Seek> Read for DirectoryReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.progress.load(Ordering::Relaxed) == u64::MAX {
            return self.inner.read(buf);
        }
        let dir = &self.directory;
        let read =
            if self.pos >= dir.end && matches!(self.phase, Phase::FooterSearch | Phase::Footer) {
                let offset = (self.pos - dir.end) as usize;
                dir.footer.get(offset..).unwrap_or_default().read(buf)?
            } else {
                let n = (buf.len() as u64).min(dir.end.saturating_sub(self.pos)) as usize;
                if self.phase == Phase::FooterSearch {
                    buf[..n].fill(0);
                    n
                } else {
                    self.inner.read(&mut buf[..n])?
                }
            };
        self.pos += read as u64;
        Ok(read)
    }
}

impl<R: Seek> Seek for DirectoryReader<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        if self.progress.load(Ordering::Relaxed) == u64::MAX {
            return self.inner.seek(from);
        }
        use Phase::*;
        let dir = &self.directory;
        let len = dir.end + dir.footer.len() as u64;
        let footer = len - END_SIZE as u64;
        let at = match from {
            End(0) => {
                self.pos = len;
                return Ok(len);
            }
            Current(0) => return Ok(self.pos),
            Start(at) => at,
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        let zip64 = dir.footer.len() > END_SIZE;
        match self.phase {
            FooterSearch | Footer if at == footer => self.phase = Footer,
            FooterSearch => {}
            Footer if zip64 && (at == dir.end || at == footer - 20) => {}
            Footer | CentralProbe if at == dir.start => {
                self.inner.seek(from)?;
                self.phase = if self.phase == Footer && !zip64 {
                    CentralProbe
                } else {
                    Central
                };
                self.progress.store(at, Ordering::Relaxed);
            }
            Central if at == self.pos => self.progress.store(at, Ordering::Relaxed),
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        self.pos = at;
        Ok(at)
    }
}
