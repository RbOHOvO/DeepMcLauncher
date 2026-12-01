//! 公开元数据二级缓存（热内存 + SQLite `cache_kv`）、在途请求合并与本地体检指纹缓存。
//!
//! 严格遵守 INV-04（仅缓存 Mojang / 加载器 / Modrinth 公开元数据，绝不写入任何凭据、令牌或用户路径）
//! 与 INV-08（镜像或网络配置热切换时即时按前缀失效相关缓存，并随最后等待者取消立即中止上游拉取）。

#[path = "meta_cache_ram.rs"]
mod ram;

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use self::ram::{
    read_java_slot, GenTracker, InflightCleanup, InflightEntry, InspectStore, JavaCacheSlot,
    RamStore, WaiterGuard,
};
use crate::content::inspector::InspectionReport;
use crate::error::{DmcError, DmcResult};
use crate::net::MirrorRegistry;
use crate::storage::AppDb;
use crate::types::JavaRuntimeInfo;

/// `cache_kv` 中公开元数据缓存条目的统一版本化前缀。
pub(crate) const META_KEY_PREFIX: &str = "meta_v1:";

/// 进程内共享的公开元数据二级缓存与单飞合并器（`Clone` 为 O(1) 引用计数复制）。
#[derive(Clone, Default)]
pub(crate) struct MetaCache {
    ram: Arc<StdRwLock<RamStore>>,
    inflight: Arc<StdMutex<HashMap<String, InflightEntry>>>,
    generations: Arc<StdMutex<GenTracker>>,
    db_write_gate: Arc<StdMutex<()>>,
    inspect_ram: Arc<StdRwLock<InspectStore>>,
    java_ram: Arc<StdRwLock<JavaCacheSlot>>,
    zh_seeded: Arc<AtomicBool>,
}

impl MetaCache {
    /// 生成当前已启用下载源的稳定范围标识，避免镜像热切后命中不同源的旧元数据。
    pub(crate) fn mirror_scope(mirrors: &MirrorRegistry) -> String {
        let ids: Vec<&str> = mirrors
            .active_snapshots()
            .into_iter()
            .map(|s| s.mirror.id())
            .collect();
        if ids.is_empty() {
            "none".to_owned()
        } else {
            ids.join("+")
        }
    }

    /// 计算缓存键的 64 位十六进制 SHA-256 摘要，保证 SQLite 键紧凑且无特殊字符冲突。
    pub(crate) fn hash_key(prefix: &str, canonical: &str) -> String {
        format!(
            "{prefix}{}",
            hex::encode(Sha256::digest(canonical.as_bytes()))
        )
    }

    /// 标记内置中文模组词典是否已在当前进程完成校验/灌入，避免每次搜索重复锁库计数。
    pub(crate) fn is_zh_seeded(&self) -> bool {
        self.zh_seeded.load(Ordering::Acquire)
    }

    /// 置位中文词典已就绪标记。
    pub(crate) fn mark_zh_seeded(&self) {
        self.zh_seeded.store(true, Ordering::Release);
    }

    /// 按实例 ID 与磁盘指纹读取内存中的 3 层体检结果（文件无变动时 0ms 返回）。
    pub(crate) fn get_inspection(&self, instance_id: &str, fp: &str) -> Option<InspectionReport> {
        self.inspect_ram
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(instance_id, fp)
    }

    /// 写入内存中的 3 层体检缓存，超过上限时按写入时间淘汰最旧条目。
    pub(crate) fn put_inspection(&self, id: &str, fingerprint: String, report: InspectionReport) {
        self.inspect_ram
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .put(id, fingerprint, report);
    }

    /// 失效指定实例的体检缓存。
    pub(crate) fn invalidate_inspection(&self, instance_id: &str) {
        self.inspect_ram
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(instance_id);
    }

    /// 读取热内存中的本机 Java 运行时扫描缓存，避免 `java.list` 重复拉起子进程。
    pub(crate) fn get_java(&self, ttl: Duration) -> Option<Vec<JavaRuntimeInfo>> {
        let g = self.java_ram.read().unwrap_or_else(|e| e.into_inner());
        read_java_slot(&g, ttl)
    }

    /// 写入最新扫描得到的本机 Java 运行时列表。
    pub(crate) fn put_java(&self, list: &[JavaRuntimeInfo]) {
        *self.java_ram.write().unwrap_or_else(|e| e.into_inner()) =
            Some((Instant::now(), list.to_vec()));
    }

    /// 失效本机 Java 缓存（在受管 Java 安装完成后调用）。
    pub(crate) fn invalidate_java(&self) {
        *self.java_ram.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// 仅从内存与 SQLite 尝试读取已缓存 JSON（不触发网络请求）。
    pub(crate) async fn peek_json<T: DeserializeOwned>(
        &self,
        db: Option<&Arc<AppDb>>,
        logical_key: &str,
        ram_ttl: Duration,
    ) -> Option<T> {
        let full_key = format!("{META_KEY_PREFIX}{logical_key}");
        self.read_cached_json(db, &full_key, ram_ttl).await
    }

    /// 显式写入一条公开元数据 JSON 缓存（同时更新热内存与 SQLite `cache_kv`）。
    pub(crate) fn put_json<T: Serialize>(
        &self,
        db: Option<&Arc<AppDb>>,
        logical_key: &str,
        value: &T,
        ttl: Duration,
    ) {
        if let Ok(raw) = serde_json::to_string(value) {
            let full_key = format!("{META_KEY_PREFIX}{logical_key}");
            let gen = self.advance_key_gen(&full_key);
            self.write_tier(&full_key, gen, Arc::<str>::from(raw), db.cloned(), ttl);
        }
    }

    /// 按逻辑前缀同时清除热内存、在途任务表与 SQLite `cache_kv` 中对应的缓存项。
    pub(crate) fn invalidate_prefix(&self, db: Option<&Arc<AppDb>>, logical_prefix: &str) {
        let full_prefix = format!("{META_KEY_PREFIX}{logical_prefix}");
        let _gate = self.db_write_gate.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut map = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            map.retain(|k, entry| {
                let keep = !k.starts_with(&full_prefix);
                if !keep {
                    entry.leader_cancel.cancel();
                }
                keep
            });
            let mut gens = self.generations.lock().unwrap_or_else(|e| e.into_inner());
            gens.invalidate_prefix(&full_prefix);
            self.ram
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .retain_without_prefix(&full_prefix);
            if let Some(db) = db {
                let deleted = db.delete_by_prefix(&full_prefix);
                gens.record_disk_delete(&full_prefix, deleted.is_ok());
                if let Err(error) = deleted {
                    tracing::warn!(%error, "Failed to invalidate persisted metadata");
                }
            }
        }
    }

    /// 同步清空镜像与网络相关的内存与 SQLite 元数据缓存（用于配置热提交）。
    pub(crate) fn invalidate_mirror_and_network(&self, db: Option<&Arc<AppDb>>) {
        self.invalidate_prefix(db, "mc_");
        self.invalidate_prefix(db, "loader_");
    }

    /// 统一二级缓存 + 单飞并发合并读取入口：
    /// L1 内存 → L2 SQLite → 按 `logical_key` 合并在途网络请求，仅在最后等待者取消时中止上游。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn get_or_fetch_json<T, F, Fut>(
        &self,
        db: Option<&Arc<AppDb>>,
        logical_key: &str,
        ttl: Duration,
        force_refresh: bool,
        cancel: &CancellationToken,
        should_cache: impl Fn(&T) -> bool + Send + 'static,
        fetch: F,
    ) -> DmcResult<T>
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = DmcResult<T>> + Send + 'static,
    {
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Metadata request cancelled"));
        }
        let full_key = format!("{META_KEY_PREFIX}{logical_key}");

        if !force_refresh {
            if let Some(hit) = self.read_cached_json(db, &full_key, ttl).await {
                return Ok(hit);
            }
        }

        let (mut rx, _waiter_guard) = {
            let mut map = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = (!force_refresh).then(|| map.get(&full_key)).flatten() {
                existing.waiters.fetch_add(1, Ordering::AcqRel);
                (
                    existing.rx.clone(),
                    WaiterGuard {
                        waiters: Arc::clone(&existing.waiters),
                        leader_cancel: existing.leader_cancel.clone(),
                    },
                )
            } else {
                let gen = {
                    let mut gens = self.generations.lock().unwrap_or_else(|e| e.into_inner());
                    let next = gens.advance_key(&full_key);
                    if force_refresh {
                        self.ram
                            .write()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&full_key);
                    }
                    next
                };
                self.spawn_leader(
                    &mut map,
                    full_key,
                    gen,
                    db.cloned(),
                    ttl,
                    should_cache,
                    fetch,
                )
            }
        };

        let raw = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(DmcError::cancelled("Metadata request cancelled")),
            waited = rx.wait_for(|slot| slot.is_some()) => {
                let guard = waited.map_err(|_| DmcError::internal("Metadata leader task dropped unexpectedly"))?;
                guard.as_ref().expect("wait_for ensured Some").clone()?
            }
        };
        serde_json::from_str::<T>(&raw).map_err(DmcError::from)
    }

    async fn read_cached_json<T: DeserializeOwned>(
        &self,
        db: Option<&Arc<AppDb>>,
        full_key: &str,
        ram_ttl: Duration,
    ) -> Option<T> {
        if let Some(raw) = self.read_ram(full_key) {
            if let Ok(parsed) = serde_json::from_str::<T>(&raw) {
                return Some(parsed);
            }
        }
        let db = db.cloned()?;
        let (observed_min_gen, observed_write_ver) = {
            let map = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            if map.contains_key(full_key) {
                return None;
            }
            let gens = self.generations.lock().unwrap_or_else(|e| e.into_inner());
            if !gens.disk_readable(full_key) {
                return None;
            }
            (gens.min_valid_gen(full_key), gens.write_version())
        };
        let db_key = full_key.to_owned();
        let disk = tokio::task::spawn_blocking(move || db.get(&db_key).ok().flatten())
            .await
            .ok()
            .flatten()?;
        let parsed = serde_json::from_str::<T>(&disk).ok()?;
        let map = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
        if map.contains_key(full_key) {
            return None;
        }
        let gens = self.generations.lock().unwrap_or_else(|e| e.into_inner());
        if gens.min_valid_gen(full_key) == observed_min_gen
            && gens.write_version() == observed_write_ver
        {
            self.write_ram(full_key, Arc::<str>::from(disk), ram_ttl);
            Some(parsed)
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_leader<T, F, Fut>(
        &self,
        map: &mut HashMap<String, InflightEntry>,
        full_key: String,
        gen: u64,
        db: Option<Arc<AppDb>>,
        ttl: Duration,
        should_cache: impl Fn(&T) -> bool + Send + 'static,
        fetch: F,
    ) -> (watch::Receiver<Option<DmcResult<Arc<str>>>>, WaiterGuard)
    where
        T: Serialize + Send + 'static,
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = DmcResult<T>> + Send + 'static,
    {
        let (tx, rx) = watch::channel(None);
        let waiters = Arc::new(AtomicUsize::new(1));
        let leader_cancel = CancellationToken::new();
        map.insert(
            full_key.clone(),
            InflightEntry {
                rx: rx.clone(),
                waiters: Arc::clone(&waiters),
                leader_cancel: leader_cancel.clone(),
            },
        );
        let guard = WaiterGuard {
            waiters: Arc::clone(&waiters),
            leader_cancel: leader_cancel.clone(),
        };
        let cache = self.clone();
        let fut = fetch(leader_cancel.clone());
        let cleanup = InflightCleanup {
            map: Arc::clone(&self.inflight),
            key: full_key.clone(),
            waiters,
        };
        tokio::spawn(async move {
            let outcome = fut.await;
            let serialized = outcome.and_then(|value| {
                let raw: Arc<str> = serde_json::to_string(&value)?.into();
                if should_cache(&value) && !leader_cancel.is_cancelled() {
                    cache.write_tier(&full_key, gen, Arc::clone(&raw), db, ttl);
                }
                Ok(raw)
            });
            drop(cleanup);
            let _ = tx.send(Some(serialized));
        });
        (rx, guard)
    }
}

#[cfg(test)]
#[path = "meta_cache_tests.rs"]
mod tests;
