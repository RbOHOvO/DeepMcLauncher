//! 元数据二级缓存的受限内存层（L1 RAM 字节/条数上限淘汰、本地体检指纹缓存与 Java 扫描缓存）。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::content::inspector::InspectionReport;
use crate::error::DmcResult;
use crate::storage::AppDb;
use crate::types::JavaRuntimeInfo;

#[derive(Clone)]
pub(super) struct InflightEntry {
    pub(super) rx: watch::Receiver<Option<DmcResult<Arc<str>>>>,
    pub(super) waiters: Arc<AtomicUsize>,
    pub(super) leader_cancel: CancellationToken,
}

pub(super) struct WaiterGuard {
    pub(super) waiters: Arc<AtomicUsize>,
    pub(super) leader_cancel: CancellationToken,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        if self.waiters.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.leader_cancel.cancel();
        }
    }
}

pub(super) struct InflightCleanup {
    pub(super) map: Arc<StdMutex<HashMap<String, InflightEntry>>>,
    pub(super) key: String,
    pub(super) waiters: Arc<AtomicUsize>,
}

impl Drop for InflightCleanup {
    fn drop(&mut self) {
        let mut guard = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.get(&self.key) {
            if Arc::ptr_eq(&existing.waiters, &self.waiters) {
                guard.remove(&self.key);
            }
        }
    }
}

const MAX_RAM_ENTRIES: usize = 384;
const MAX_RAM_ENTRY_BYTES: usize = 4 * 1024 * 1024;
const MAX_RAM_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_INSPECT_ENTRIES: usize = 32;

#[derive(Clone)]
struct RamEntry {
    payload: Arc<str>,
    expires_at: Instant,
}

/// 受条数与总字节双重配额保护的 L1 字符串缓存，超限时先清过期项再淘汰最早到期项。
#[derive(Default)]
pub(super) struct RamStore {
    entries: HashMap<String, RamEntry>,
    total_bytes: usize,
}

impl RamStore {
    pub(super) fn get(&self, key: &str, now: Instant) -> Option<Arc<str>> {
        self.entries
            .get(key)
            .filter(|e| e.expires_at > now)
            .map(|e| Arc::clone(&e.payload))
    }

    pub(super) fn remove(&mut self, key: &str) {
        if let Some(old) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.payload.len());
        }
    }

    pub(super) fn retain_without_prefix(&mut self, full_prefix: &str) {
        self.entries.retain(|k, e| {
            let keep = !k.starts_with(full_prefix);
            if !keep {
                self.total_bytes = self.total_bytes.saturating_sub(e.payload.len());
            }
            keep
        });
    }

    fn evict_expired(&mut self, now: Instant) {
        self.entries.retain(|_, e| {
            let alive = e.expires_at > now;
            if !alive {
                self.total_bytes = self.total_bytes.saturating_sub(e.payload.len());
            }
            alive
        });
    }

    pub(super) fn insert(
        &mut self,
        key: String,
        payload: Arc<str>,
        expires_at: Instant,
        now: Instant,
    ) {
        let new_len = payload.len();
        if new_len > MAX_RAM_ENTRY_BYTES {
            self.remove(&key);
            return;
        }
        self.remove(&key);
        if self.entries.len() >= MAX_RAM_ENTRIES
            || self.total_bytes.saturating_add(new_len) > MAX_RAM_TOTAL_BYTES
        {
            self.evict_expired(now);
            while self.entries.len() >= MAX_RAM_ENTRIES
                || self.total_bytes.saturating_add(new_len) > MAX_RAM_TOTAL_BYTES
            {
                let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.expires_at)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                self.remove(&oldest);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(new_len);
        self.entries.insert(
            key,
            RamEntry {
                payload,
                expires_at,
            },
        );
    }
}

struct InspectEntry {
    inserted_at: Instant,
    fingerprint: String,
    report: InspectionReport,
}

/// 实例 3 层体检结果的热内存指纹缓存（满容时按写入时间淘汰最旧条目）。
#[derive(Default)]
pub(super) struct InspectStore {
    entries: HashMap<String, InspectEntry>,
}

impl InspectStore {
    pub(super) fn get(&self, instance_id: &str, fp: &str) -> Option<InspectionReport> {
        self.entries
            .get(instance_id)
            .filter(|e| e.fingerprint == fp)
            .map(|e| e.report.clone())
    }

    pub(super) fn put(&mut self, id: &str, fingerprint: String, report: InspectionReport) {
        if self.entries.len() >= MAX_INSPECT_ENTRIES && !self.entries.contains_key(id) {
            if let Some(evict) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.inserted_at)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&evict);
            }
        }
        self.entries.insert(
            id.to_owned(),
            InspectEntry {
                inserted_at: Instant::now(),
                fingerprint,
                report,
            },
        );
    }

    pub(super) fn remove(&mut self, instance_id: &str) {
        self.entries.remove(instance_id);
    }
}

/// 本机 Java 运行时列表的带 TTL 单槽缓存。
pub(super) type JavaCacheSlot = Option<(Instant, Vec<JavaRuntimeInfo>)>;

pub(super) fn read_java_slot(slot: &JavaCacheSlot, ttl: Duration) -> Option<Vec<JavaRuntimeInfo>> {
    let now = Instant::now();
    slot.as_ref()
        .filter(|(ts, _)| now.saturating_duration_since(*ts) < ttl)
        .map(|(_, list)| list.clone())
}

const MAX_TRACKED_KEY_GENS: usize = 2048;

/// 每键与按前缀的发布代次追踪器，防止 `force_refresh` / 显式写入 / 前缀失效前的旧请求覆盖新缓存。
#[derive(Default)]
pub(super) struct GenTracker {
    next_gen: u64,
    write_version: u64,
    floor_gen: u64,
    key_min_gen: HashMap<String, u64>,
    prefix_cutoffs: HashMap<String, u64>,
    unreadable_prefixes: HashSet<String>,
}

impl GenTracker {
    /// 为新的拉取或显式写入分配递增代次，并将该键的最低有效代次推进至新代次。
    pub(super) fn advance_key(&mut self, full_key: &str) -> u64 {
        self.next_gen = self.next_gen.saturating_add(1);
        self.write_version = self.write_version.saturating_add(1);
        let gen = self.next_gen;
        if self.key_min_gen.len() >= MAX_TRACKED_KEY_GENS
            && !self.key_min_gen.contains_key(full_key)
        {
            if let Some((oldest_key, oldest_gen)) = self
                .key_min_gen
                .iter()
                .min_by_key(|(_, &g)| g)
                .map(|(k, &g)| (k.clone(), g))
            {
                self.key_min_gen.remove(&oldest_key);
                self.floor_gen = self.floor_gen.max(oldest_gen);
            }
        }
        self.key_min_gen.insert(full_key.to_owned(), gen);
        gen
    }

    /// On failed SQLite invalidation keep serving only newly fetched or hot values.
    pub(super) fn record_disk_delete(&mut self, prefix: &str, success: bool) {
        if success {
            self.unreadable_prefixes.remove(prefix);
        } else {
            self.unreadable_prefixes.insert(prefix.to_owned());
        }
    }

    pub(super) fn disk_readable(&self, key: &str) -> bool {
        !self
            .unreadable_prefixes
            .iter()
            .any(|prefix| key.starts_with(prefix))
    }

    /// 推进匹配指定前缀的所有键的最低有效代次，拦截失效前已发起的旧请求回写。
    pub(super) fn invalidate_prefix(&mut self, full_prefix: &str) -> u64 {
        self.next_gen = self.next_gen.saturating_add(1);
        self.write_version = self.write_version.saturating_add(1);
        let gen = self.next_gen;
        self.prefix_cutoffs.insert(full_prefix.to_owned(), gen);
        for (key, min_gen) in &mut self.key_min_gen {
            if key.starts_with(full_prefix) && *min_gen < gen {
                *min_gen = gen;
            }
        }
        gen
    }

    /// 在向热内存发布新值时递增写入版本号，阻断并发磁盘回读用旧值覆写新值。
    pub(super) fn bump_write_version(&mut self) {
        self.write_version = self.write_version.saturating_add(1);
    }

    /// 返回当前热内存写入版本号。
    pub(super) fn write_version(&self) -> u64 {
        self.write_version
    }

    /// 读取指定键当前的最低有效代次快照（用于磁盘回填热内存前后的并发失效复核）。
    pub(super) fn min_valid_gen(&self, full_key: &str) -> u64 {
        let mut min_gen = self.floor_gen;
        if let Some(&kg) = self.key_min_gen.get(full_key) {
            min_gen = min_gen.max(kg);
        }
        for (prefix, &pg) in &self.prefix_cutoffs {
            if full_key.starts_with(prefix.as_str()) {
                min_gen = min_gen.max(pg);
            }
        }
        min_gen
    }

    /// 判断候选发布代次是否仍为该键当前最新有效代次。
    pub(super) fn is_current(&self, full_key: &str, candidate_gen: u64) -> bool {
        candidate_gen > 0 && candidate_gen >= self.min_valid_gen(full_key)
    }
}

impl super::MetaCache {
    pub(super) fn advance_key_gen(&self, full_key: &str) -> u64 {
        self.generations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .advance_key(full_key)
    }

    pub(super) fn write_tier(
        &self,
        full_key: &str,
        gen: u64,
        raw: Arc<str>,
        db: Option<Arc<AppDb>>,
        ttl: Duration,
    ) {
        {
            let mut gens = self.generations.lock().unwrap_or_else(|e| e.into_inner());
            if !gens.is_current(full_key, gen) {
                return;
            }
            gens.bump_write_version();
            self.write_ram(full_key, Arc::clone(&raw), ttl);
        }
        if let Some(db) = db {
            let key = full_key.to_owned();
            let ttl_secs = Some(ttl.as_secs().max(1));
            let gens = Arc::clone(&self.generations);
            let gate = Arc::clone(&self.db_write_gate);
            tokio::task::spawn_blocking(move || {
                let _guard = gate.lock().unwrap_or_else(|e| e.into_inner());
                if !gens
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_current(&key, gen)
                {
                    return;
                }
                let _ = db.set_with_ttl(&key, &raw, ttl_secs);
            });
        }
    }

    pub(super) fn read_ram(&self, full_key: &str) -> Option<Arc<str>> {
        self.ram
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(full_key, Instant::now())
    }

    pub(super) fn write_ram(&self, full_key: &str, payload: Arc<str>, ttl: Duration) {
        let now = Instant::now();
        let expires_at = now.checked_add(ttl).unwrap_or(now);
        self.ram.write().unwrap_or_else(|e| e.into_inner()).insert(
            full_key.to_owned(),
            payload,
            expires_at,
            now,
        );
    }
}
