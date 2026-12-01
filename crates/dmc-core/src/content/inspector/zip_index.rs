//! 只读索引 JAR 中央目录，并为整棵嵌套树共享字节、条目和深度预算。

#[path = "zip_dir.rs"]
mod dir;

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Seek};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zip::read::{ArchiveOffset, Config};
use zip::ZipArchive;

use self::dir::{read_directory, DirectoryReader};
use crate::error::{DmcError, DmcResult};
use crate::traits::ReadOnlyZipIndex;

/// 根 JAR 深度为零，最多向内扫描三层。
pub const MAX_JIJ_DEPTH: usize = 3;
/// 每棵 JAR 树最多读取的中央目录及解压数据字节数。
pub const MAX_TREE_READ_BYTES: u64 = 64 * 1024 * 1024;
/// 单个元数据描述文件最多可解压的字节数。
pub const MAX_DESCRIPTOR_BYTES: usize = 1024 * 1024;
/// 每棵 JAR 树最多扫描的中央目录条目数。
pub const MAX_TREE_ENTRIES: usize = 4_096;

const EXCLUDED_PREFIXES: &[&str] = &[
    "META-INF/",
    "net/minecraft/",
    "com/mojang/",
    "java/",
    "javax/",
    "jdk/",
    "sun/",
    "org/lwjgl/",
];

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
    DmcError::invalid_params("JAR_INVALID_ZIP：ZIP 目录、头部或数据无效")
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
        let mut remaining = budget.remaining.lock().unwrap_or_else(|e| e.into_inner());
        let directory = read_directory(&mut reader, &mut remaining)?;
        let archive_offset = ArchiveOffset::Known(directory.archive_offset);
        let end = directory.end;
        let central_start = directory.start;
        let progress = Arc::new(AtomicU64::new(directory.start));
        let reader = DirectoryReader::new(reader, directory, progress.clone());
        let mut archive = ZipArchive::with_config(Config { archive_offset }, reader)
            .map_err(|_| malformed_zip())?;
        if progress.swap(u64::MAX, Ordering::Relaxed) != end {
            return Err(malformed_zip());
        }
        let mut entries = HashMap::with_capacity(archive.len());
        // Opening a raw member checks the local signature without inflating its payload.
        let mut spans = Vec::with_capacity(archive.len());
        for index in 0..archive.len() {
            let entry = archive.by_index_raw(index).map_err(|_| malformed_zip())?;
            let data_end = entry
                .data_start()
                .checked_add(entry.compressed_size())
                .filter(|end| *end <= central_start)
                .ok_or_else(malformed_zip)?;
            spans.push((entry.header_start(), data_end));
            let path = normalize_path(entry.name());
            if !path.ends_with('/') && entries.insert(path.into_owned(), index).is_some() {
                return Err(malformed_zip());
            }
        }
        spans.sort_unstable();
        if spans.windows(2).any(|pair| pair[0].1 > pair[1].0) {
            return Err(malformed_zip());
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
            .get(normalize_path(path).as_ref())
            .ok_or_else(|| DmcError::not_found("ZIP 条目不存在"))?;
        let mut remaining = self
            .budget
            .remaining
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut archive = self.archive.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut bytes = Vec::with_capacity(declared.min(64 * 1024) as usize);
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
        self.entries
            .contains_key(normalize_path(entry_path).as_ref())
    }

    fn read_entry_bytes(&self, entry_path: &str, max_bytes: usize) -> DmcResult<Vec<u8>> {
        let cap = MAX_DESCRIPTOR_BYTES.min(self.budget.config.max_descriptor_bytes);
        self.read_with_limit(entry_path, max_bytes.min(cap) as u64)
    }

    fn collect_top_level_packages(&self) -> Vec<String> {
        let mut packages = BTreeSet::new();
        for name in self.entries.keys() {
            if !name.ends_with(".class")
                || EXCLUDED_PREFIXES
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            {
                continue;
            }
            if let Some(prefix) = extract_package_prefix(name) {
                packages.insert(prefix);
            }
        }
        // Most classes share a package. Allocate the dotted form once per distinct prefix.
        packages
            .into_iter()
            .map(|prefix| prefix.replace('/', "."))
            .collect()
    }
}

fn is_pkg_segment(seg: &str) -> bool {
    if seg.is_empty() {
        return false;
    }
    if seg.is_ascii() {
        seg.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
    } else {
        seg.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
    }
}

/// 零分配提取 Java 类路径的 2~3 段合法包名前缀（语义等价于 `^([\w$]+(?:/[\w$]+){1,2})/`）。
pub(super) fn extract_package_prefix(name: &str) -> Option<&str> {
    let bytes = name.as_bytes();
    let slash1 = bytes.iter().position(|&b| b == b'/')?;
    if !is_pkg_segment(&name[..slash1]) {
        return None;
    }
    let slash2 = slash1 + 1 + bytes[slash1 + 1..].iter().position(|&b| b == b'/')?;
    if !is_pkg_segment(&name[slash1 + 1..slash2]) {
        return None;
    }
    if let Some(rel_slash3) = bytes[slash2 + 1..].iter().position(|&b| b == b'/') {
        let slash3 = slash2 + 1 + rel_slash3;
        if is_pkg_segment(&name[slash2 + 1..slash3]) {
            return Some(&name[..slash3]);
        }
    }
    Some(&name[..slash2])
}

fn normalize_path(path: &str) -> Cow<'_, str> {
    if !path.contains('\\') {
        let mut rest = path;
        while let Some(next) = rest.strip_prefix('/').or_else(|| rest.strip_prefix("./")) {
            rest = next;
        }
        return Cow::Borrowed(rest);
    }
    let replaced = path.replace('\\', "/");
    let mut rest = replaced.as_str();
    while let Some(next) = rest.strip_prefix('/').or_else(|| rest.strip_prefix("./")) {
        rest = next;
    }
    if rest.len() == replaced.len() {
        Cow::Owned(replaced)
    } else {
        Cow::Owned(rest.to_owned())
    }
}
