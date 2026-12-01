//! 已安装模组单文件有界 LRU 缓存与有界并行扫描调度。
//!
//! 缓存单个普通 JAR 的三组流式哈希与展示元数据；在 Unix 以 `(mods_dir, dev, ino, len, mtime_ns)`、
//! 在 Windows 以 `(mods_dir, base_stem_without_disabled, len, mtime_ns)` 为键，切换 `.disabled` 时零重算。

use std::collections::{BTreeMap, HashMap};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::UNIX_EPOCH;

use super::super::mod_meta::ModDisplayMeta;
use super::InstalledModEntry;
use crate::error::{DmcError, DmcResult};

/// 单文件模组元数据与指纹缓存容量上限（LRU 淘汰）。
pub(super) const MAX_MOD_FILE_CACHE: usize = 2048;

/// 未命中文件数达到该阈值时启用有界并行哈希与元数据提取。
pub(super) const PARALLEL_MOD_SCAN_THRESHOLD: usize = 8;

/// 单个未变更模组文件的可复用计算结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CachedModFile {
    pub(super) sha256: String,
    pub(super) sha1: String,
    pub(super) sha512: String,
    pub(super) display_meta: ModDisplayMeta,
}

/// 支持 `.disabled` 启停零重算的单文件缓存键。
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct ModCacheKey {
    mods_dir: PathBuf,
    dev: u64,
    ino: u64,
    len: u64,
    mtime_ns: i128,
}

/// 支持 `.disabled` 启停零重算的单文件缓存键（非 Unix 平台按规范目录 + 去后缀基础名定位）。
#[cfg(not(unix))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct ModCacheKey {
    mods_dir: PathBuf,
    base_stem: String,
    len: u64,
    mtime_ns: i128,
}

impl ModCacheKey {
    /// 基于规范 `mods/` 目录、文件名与普通文件元信息构造缓存键；缺失修改时间时跳过缓存。
    pub(super) fn from_metadata(
        canonical_mods_dir: &Path,
        file_name: &str,
        meta: &Metadata,
    ) -> Option<Self> {
        let mtime_ns = metadata_mtime_ns(meta)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let _ = file_name;
            Some(Self {
                mods_dir: canonical_mods_dir.to_path_buf(),
                dev: meta.dev(),
                ino: meta.ino(),
                len: meta.len(),
                mtime_ns,
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self {
                mods_dir: canonical_mods_dir.to_path_buf(),
                base_stem: base_stem_without_disabled(file_name),
                len: meta.len(),
                mtime_ns,
            })
        }
    }
}

/// 剥离末尾大小写不敏感的 `.disabled` 后缀并统一小写，用于跨启停状态复用缓存键。
#[cfg_attr(unix, allow(dead_code))]
pub(super) fn base_stem_without_disabled(file_name: &str) -> String {
    let lower = file_name.to_ascii_lowercase();
    lower.strip_suffix(".disabled").unwrap_or(&lower).to_owned()
}

fn metadata_mtime_ns(meta: &Metadata) -> Option<i128> {
    let modified = meta.modified().ok()?;
    match modified.duration_since(UNIX_EPOCH) {
        Ok(duration) => i128::try_from(duration.as_nanos()).ok(),
        Err(err) => i128::try_from(err.duration().as_nanos())
            .ok()
            .and_then(i128::checked_neg),
    }
}

/// 提取文件修改时间的 Unix 秒戳。
pub(super) fn metadata_modified_unix(meta: &Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .map(chrono::DateTime::<chrono::Utc>::from)
        .map(|time| time.timestamp())
}

/// 将单文件缓存条目还原为当前文件名与启停态对应的 [`InstalledModEntry`]。
pub(super) fn entry_from_cached(
    file_name: String,
    rel_path: String,
    size_bytes: u64,
    modified_at: Option<i64>,
    cached: &CachedModFile,
) -> InstalledModEntry {
    InstalledModEntry {
        enabled: !file_name.to_ascii_lowercase().ends_with(".disabled"),
        file_name,
        rel_path,
        size_bytes,
        sha256: cached.sha256.clone(),
        sha1: cached.sha1.clone(),
        sha512: cached.sha512.clone(),
        modified_at,
        mod_id: cached.display_meta.mod_id.clone(),
        display_name: cached.display_meta.display_name.clone(),
        version: cached.display_meta.version.clone(),
        description: cached.display_meta.description.clone(),
        authors: cached.display_meta.authors.clone(),
        icon_data_url: cached.display_meta.icon_data_url.clone(),
        icon_url: None,
        mcmod_url: None,
        modrinth_url: None,
    }
}

struct LruSlot {
    value: Arc<CachedModFile>,
    last_used: u64,
}

struct LruInner {
    capacity: usize,
    entries: HashMap<ModCacheKey, LruSlot>,
    order: BTreeMap<u64, ModCacheKey>,
    clock: u64,
}

impl LruInner {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: HashMap::new(),
            order: BTreeMap::new(),
            clock: 0,
        }
    }

    fn get(&mut self, key: &ModCacheKey) -> Option<Arc<CachedModFile>> {
        let slot = self.entries.get_mut(key)?;
        let order_key = self
            .order
            .remove(&slot.last_used)
            .unwrap_or_else(|| key.clone());
        self.clock = self.clock.wrapping_add(1);
        slot.last_used = self.clock;
        self.order.insert(self.clock, order_key);
        Some(Arc::clone(&slot.value))
    }

    fn insert(&mut self, key: ModCacheKey, value: Arc<CachedModFile>) -> Option<LruSlot> {
        let removed = if let Some(previous) = self.entries.remove(&key) {
            self.order.remove(&previous.last_used);
            Some(previous)
        } else if self.entries.len() >= self.capacity {
            self.order
                .pop_first()
                .and_then(|(_, oldest)| self.entries.remove(&oldest))
        } else {
            None
        };
        self.clock = self.clock.wrapping_add(1);
        self.order.insert(self.clock, key.clone());
        self.entries.insert(
            key,
            LruSlot {
                value,
                last_used: self.clock,
            },
        );
        removed
    }
}

/// 线程安全、有界容量的单文件模组指纹与展示元数据 LRU 缓存。
pub(super) struct ModFileCache {
    inner: Mutex<LruInner>,
    #[cfg(test)]
    computed: AtomicUsize,
}

impl Default for ModFileCache {
    fn default() -> Self {
        Self::with_capacity(MAX_MOD_FILE_CACHE)
    }
}

impl ModFileCache {
    /// 创建指定容量的单文件 LRU 缓存。
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(LruInner::with_capacity(capacity)),
            #[cfg(test)]
            computed: AtomicUsize::new(0),
        }
    }

    /// 命中时刷新 LRU 访问顺序并返回共享缓存值。
    pub(super) fn get(&self, key: &ModCacheKey) -> Option<Arc<CachedModFile>> {
        self.inner
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(key)
    }

    /// 写入缓存并在锁外释放被淘汰条目。
    pub(super) fn insert(&self, key: ModCacheKey, value: Arc<CachedModFile>) {
        let evicted = self
            .inner
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(key, value);
        drop(evicted);
    }

    #[cfg(test)]
    pub(super) fn record_computed(&self) {
        self.computed.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn computed_count(&self) -> usize {
        self.computed.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .entries
            .len()
    }
}

/// 进程共享的已安装模组单文件缓存。
pub(super) fn global_mod_file_cache() -> &'static ModFileCache {
    static CACHE: LazyLock<ModFileCache> = LazyLock::new(ModFileCache::default);
    &CACHE
}

/// 扫描未命中缓存的模组文件；条目数 `>= 8` 时使用有界多线程动态认领执行。
pub(super) fn scan_missing_mods<T, F>(items: &[T], scan: F) -> DmcResult<Vec<InstalledModEntry>>
where
    T: Sync,
    F: Fn(&T) -> DmcResult<InstalledModEntry> + Sync,
{
    if items.len() < PARALLEL_MOD_SCAN_THRESHOLD {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(scan(item)?);
        }
        return Ok(out);
    }
    let workers = std::thread::available_parallelism()
        .map(|count| count.get().clamp(2, 6))
        .unwrap_or(4)
        .min(items.len());
    let cursor = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| -> DmcResult<Vec<InstalledModEntry>> {
                let mut local = Vec::new();
                loop {
                    if failed.load(Ordering::Relaxed) {
                        return Ok(local);
                    }
                    let idx = cursor.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(idx) else {
                        return Ok(local);
                    };
                    match scan(item) {
                        Ok(entry) => local.push(entry),
                        Err(err) => {
                            failed.store(true, Ordering::Relaxed);
                            return Err(err);
                        }
                    }
                }
            }));
        }
        let mut out = Vec::with_capacity(items.len());
        for handle in handles {
            let chunk = handle
                .join()
                .map_err(|_| DmcError::internal("Mod scan worker panicked"))??;
            out.extend(chunk);
        }
        Ok(out)
    })
}

/// 尝试命中单文件缓存并直接组装 [`InstalledModEntry`]。
pub(super) fn try_get_cached_entry(
    file_cache: Option<&ModFileCache>,
    canon_mods_dir: &Path,
    file_name: &str,
    rel_path: &str,
    meta: &Metadata,
) -> Option<InstalledModEntry> {
    let cache = file_cache?;
    let key = ModCacheKey::from_metadata(canon_mods_dir, file_name, meta)?;
    let cached = cache.get(&key)?;
    Some(entry_from_cached(
        file_name.to_owned(),
        rel_path.to_owned(),
        meta.len(),
        metadata_modified_unix(meta),
        &cached,
    ))
}
