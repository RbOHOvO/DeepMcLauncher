//! 线程安全下载源注册表（`MirrorRegistry`），支持按镜像独立 `CancellationToken` 热开关切源。
//! Thread-safe download mirror registry supporting hot enable/disable with per-mirror tokens.

pub mod providers;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::traits::DownloadMirror;
use crate::types::{MirrorEntry, MirrorSettings};

pub use providers::{
    BmclapiMirror, MojangOfficialMirror, DEFAULT_BMCLAPI_429_BASE_BACKOFF,
    DEFAULT_BMCLAPI_BASE_URL, MAX_429_BACKOFF,
};

/// Immutable snapshot of an enabled mirror for a download attempt.
#[derive(Clone)]
pub struct ActiveMirrorSnapshot {
    pub mirror: Arc<dyn DownloadMirror>,
    pub effective_priority: i32,
    pub cancel_token: CancellationToken,
    pub semaphore: Arc<Semaphore>,
}

impl fmt::Debug for ActiveMirrorSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActiveMirrorSnapshot")
            .field("id", &self.mirror.id())
            .field("priority", &self.effective_priority)
            .field("is_official", &self.mirror.is_official())
            .finish()
    }
}

struct RegisteredMirrorEntry {
    mirror: Arc<dyn DownloadMirror>,
    enabled: bool,
    priority_override: Option<i32>,
    cancel_token: CancellationToken,
    semaphore: Arc<Semaphore>,
}

impl RegisteredMirrorEntry {
    fn set_enabled(&mut self, enabled: bool) {
        if self.enabled && !enabled {
            self.enabled = false;
            self.cancel_token.cancel();
        } else if !self.enabled && enabled {
            self.cancel_token = CancellationToken::new();
            self.enabled = true;
        }
    }
}

struct MirrorRegistryInner {
    entries: BTreeMap<String, RegisteredMirrorEntry>,
    priority_order: Vec<String>,
}

/// Thread-safe registry of download mirrors supporting hot enable/disable (INV-08).
pub struct MirrorRegistry {
    inner: RwLock<MirrorRegistryInner>,
}

impl fmt::Debug for MirrorRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let active_ids: Vec<&'static str> = self
            .active_snapshots()
            .into_iter()
            .map(|s| s.mirror.id())
            .collect();
        f.debug_struct("MirrorRegistry")
            .field("active_mirrors", &active_ids)
            .finish()
    }
}

impl Default for MirrorRegistry {
    fn default() -> Self {
        Self::from_settings(&MirrorSettings::default())
    }
}

impl MirrorRegistry {
    pub fn empty() -> Self {
        Self {
            inner: RwLock::new(MirrorRegistryInner {
                entries: BTreeMap::new(),
                priority_order: Vec::new(),
            }),
        }
    }

    pub fn from_settings(settings: &MirrorSettings) -> Self {
        let registry = Self::empty();
        registry.register_with_priority(
            Arc::new(BmclapiMirror::new(settings.bmclapi.priority, 16)),
            settings.bmclapi.enabled,
            Some(settings.bmclapi.priority),
        );
        registry.register_with_priority(
            Arc::new(MojangOfficialMirror::new(settings.mojang.priority, 16)),
            settings.mojang.enabled,
            Some(settings.mojang.priority),
        );
        if let Ok(mut guard) = registry.inner.write() {
            guard.priority_order = settings.priority_order.clone();
        }
        registry
    }

    pub fn register(&self, mirror: Arc<dyn DownloadMirror>, enabled: bool) {
        self.register_with_priority(mirror, enabled, None);
    }

    pub fn register_with_priority(
        &self,
        mirror: Arc<dyn DownloadMirror>,
        enabled: bool,
        priority_override: Option<i32>,
    ) {
        let id = mirror.id().to_string();
        let max_conc = mirror.max_concurrency().max(1);
        if let Ok(mut guard) = self.inner.write() {
            if let Some(prev) = guard.entries.remove(&id) {
                prev.cancel_token.cancel();
            }
            let token = CancellationToken::new();
            if !enabled {
                token.cancel();
            }
            guard.entries.insert(
                id,
                RegisteredMirrorEntry {
                    mirror,
                    enabled,
                    priority_override,
                    cancel_token: token,
                    semaphore: Arc::new(Semaphore::new(max_conc)),
                },
            );
        }
    }

    /// Dynamically enables or disables a mirror, cancelling only its own `CancellationToken`.
    pub fn set_mirror_enabled(&self, mirror_id: &str, enabled: bool) -> bool {
        let Ok(mut guard) = self.inner.write() else {
            return false;
        };
        let Some(entry) = guard.entries.get_mut(mirror_id) else {
            return false;
        };
        entry.set_enabled(enabled);
        true
    }

    pub fn apply_settings(&self, settings: &MirrorSettings) {
        if let Ok(mut guard) = self.inner.write() {
            guard.priority_order = settings.priority_order.clone();
            Self::apply_entry_setting(&mut guard.entries, "bmclapi", &settings.bmclapi);
            Self::apply_entry_setting(&mut guard.entries, "mojang", &settings.mojang);
        }
    }

    fn apply_entry_setting(
        entries: &mut BTreeMap<String, RegisteredMirrorEntry>,
        id: &str,
        cfg: &MirrorEntry,
    ) {
        if let Some(entry) = entries.get_mut(id) {
            entry.priority_override = Some(cfg.priority);
            entry.set_enabled(cfg.enabled);
        }
    }

    pub fn is_mirror_enabled(&self, mirror_id: &str) -> bool {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.entries.get(mirror_id).map(|e| e.enabled))
            .unwrap_or(false)
    }

    pub fn mirror_cancel_token(&self, mirror_id: &str) -> Option<CancellationToken> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.entries.get(mirror_id).map(|e| e.cancel_token.clone()))
    }

    pub fn has_any_active_mirror(&self) -> bool {
        self.inner
            .read()
            .ok()
            .map(|g| g.entries.values().any(|e| e.enabled))
            .unwrap_or(false)
    }

    /// Returns enabled mirrors ordered by highest effective priority first, then `priority_order`,
    /// then deterministic lexicographical `id`.
    pub fn active_snapshots(&self) -> Vec<ActiveMirrorSnapshot> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };

        let mut list: Vec<(usize, ActiveMirrorSnapshot)> = guard
            .entries
            .values()
            .filter(|e| e.enabled)
            .map(|e| {
                let effective_priority = e.priority_override.unwrap_or_else(|| e.mirror.priority());
                let order_idx = guard
                    .priority_order
                    .iter()
                    .position(|id| id == e.mirror.id())
                    .unwrap_or(usize::MAX);
                (
                    order_idx,
                    ActiveMirrorSnapshot {
                        mirror: Arc::clone(&e.mirror),
                        effective_priority,
                        cancel_token: e.cancel_token.clone(),
                        semaphore: Arc::clone(&e.semaphore),
                    },
                )
            })
            .collect();

        list.sort_by(|(idx_a, a), (idx_b, b)| {
            b.effective_priority
                .cmp(&a.effective_priority)
                .then_with(|| idx_a.cmp(idx_b))
                .then_with(|| a.mirror.id().cmp(b.mirror.id()))
        });

        list.into_iter().map(|(_, snap)| snap).collect()
    }
}
