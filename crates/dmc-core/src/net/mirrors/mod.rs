//! 下载镜像源注册表（`MirrorRegistry`），支持按镜像独立令牌的毫秒级热开关切源（`INV-08`）。
//!
//! 每个注册进来的下载源（如 `bmclapi`、`mojang`）都拥有各自独立的并发信号量与 `CancellationToken`：
//! 当玩家在界面关闭 BMCLAPI 时，只会精准取消 BMCLAPI 的在途请求，让下载器立刻携带已有 `.part` 切往官方源续传，
//! 绝不误杀其他正常镜像连接；重新开启时会自动换发全新未取消令牌。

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

/// 单次下载尝试读取的已启用镜像源不可变快照。
#[derive(Clone)]
pub struct ActiveMirrorSnapshot {
    /// 镜像策略实现（提供 URL 改写规则与源属性）。
    pub mirror: Arc<dyn DownloadMirror>,
    /// 叠加用户配置覆盖后的最终生效优先级（数值越大越优先）。
    pub effective_priority: i32,
    /// 绑定当前启用周期的取消令牌；该源被热关闭时立即触发。
    pub cancel_token: CancellationToken,
    /// 单镜像独立并发上限信号量，防止单一镜像耗尽连接。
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
        // 启用 -> 禁用：立即 cancel 当前令牌以打断该源上的在途流；
        // 禁用 -> 启用：必须生成全新的 CancellationToken，否则已取消的旧令牌会导致新请求秒退。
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

/// 线程安全的下载镜像源注册表，支持运行时热开关与优先级重排（`INV-08`）。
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
    /// 创建不含任何下载源的空注册表（供测试或完全自定义装配使用）。
    pub fn empty() -> Self {
        Self {
            inner: RwLock::new(MirrorRegistryInner {
                entries: BTreeMap::new(),
                priority_order: Vec::new(),
            }),
        }
    }

    /// 根据 `MirrorSettings` 初始化包含内置 `bmclapi` 与 `mojang` 双源的注册表。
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

    /// 按镜像自身默认优先级注册或替换一个下载源。
    pub fn register(&self, mirror: Arc<dyn DownloadMirror>, enabled: bool) {
        self.register_with_priority(mirror, enabled, None);
    }

    /// 注册或替换下载源并指定显式优先级覆盖值；若同 `id` 旧源存在则先取消其旧令牌。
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

    /// 动态启用或禁用指定镜像源；禁用时仅取消该镜像自己的 `CancellationToken`。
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

    /// 将最新持久化的 `MirrorSettings` 同步应用到内存注册表（更新优先级与启停状态）。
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

    /// 查询指定 `mirror_id` 当前是否处于启用状态。
    pub fn is_mirror_enabled(&self, mirror_id: &str) -> bool {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.entries.get(mirror_id).map(|e| e.enabled))
            .unwrap_or(false)
    }

    /// 按实际地址识别专属镜像，即使该镜像已关闭也不将它归入官方直连源。
    pub(crate) fn explicit_provider(&self, url: &url::Url) -> Option<&'static str> {
        if providers::is_bmclapi_host(url) {
            return Some("bmclapi");
        }
        self.inner
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .entries
            .values()
            .find(|e| e.mirror.owns_url(url))
            .map(|e| e.mirror.id())
    }

    /// 获取指定镜像源当前的取消令牌副本；未注册时返回 `None`。
    pub fn mirror_cancel_token(&self, mirror_id: &str) -> Option<CancellationToken> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.entries.get(mirror_id).map(|e| e.cancel_token.clone()))
    }

    /// 判断当前是否至少还有一个已启用的下载源（全关时下载器进入 `PAUSED_NO_MIRROR` 保进度暂停态）。
    pub fn has_any_active_mirror(&self) -> bool {
        self.inner
            .read()
            .ok()
            .map(|g| g.entries.values().any(|e| e.enabled))
            .unwrap_or(false)
    }

    pub(crate) fn has_multiple_active_mirrors(&self) -> bool {
        self.inner.read().is_ok_and(|guard| {
            guard
                .entries
                .values()
                .filter(|entry| entry.enabled)
                .nth(1)
                .is_some()
        })
    }

    /// 返回当前所有已启用镜像的快照列表，按「生效优先级降序 -> `priority_order` 顺序 -> `id` 字典序」稳定排列。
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
