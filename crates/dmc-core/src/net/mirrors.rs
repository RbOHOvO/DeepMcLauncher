use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::traits::DownloadMirror;
use crate::types::{AssetKind, MirrorSettings};

/// Official BMCLAPI base endpoint.
pub const DEFAULT_BMCLAPI_BASE_URL: &str = "https://bmclapi2.bangbang93.com";

/// Default polite base backoff when BMCLAPI responds with HTTP `429 Too Many Requests`.
pub const DEFAULT_BMCLAPI_429_BASE_BACKOFF: Duration = Duration::from_millis(500);

/// Maximum single sleep cap for `429` Retry-After / exponential backoff.
pub const MAX_429_BACKOFF: Duration = Duration::from_secs(10);

/// Mojang / upstream official direct download source (`id = "mojang"`, `is_official = true`).
#[derive(Debug, Clone)]
pub struct MojangOfficialMirror {
    priority: i32,
    max_concurrency: usize,
}

impl Default for MojangOfficialMirror {
    fn default() -> Self {
        Self {
            priority: 10,
            max_concurrency: 16,
        }
    }
}

impl MojangOfficialMirror {
    pub fn new(priority: i32, max_concurrency: usize) -> Self {
        Self {
            priority,
            max_concurrency: max_concurrency.max(1),
        }
    }
}

#[async_trait]
impl DownloadMirror for MojangOfficialMirror {
    fn id(&self) -> &'static str {
        "mojang"
    }

    fn display_name(&self) -> &'static str {
        "Mojang Official"
    }

    fn priority(&self) -> i32 {
        self.priority
    }

    fn is_official(&self) -> bool {
        true
    }

    fn max_concurrency(&self) -> usize {
        self.max_concurrency
    }

    fn rewrite_url(&self, original_url: &str, _kind: AssetKind) -> Option<String> {
        let parsed = url::Url::parse(original_url).ok()?;
        if matches!(parsed.scheme(), "http" | "https") {
            Some(original_url.to_string())
        } else {
            None
        }
    }
}

/// BMCLAPI domestic mirror (`id = "bmclapi"`, `priority = 100`).
///
/// Rewrites Mojang manifests/client/assets/libraries, Fabric Meta/Maven, NeoForge/Forge Maven,
/// and `authlib-injector` URLs according to BMCLAPI routing conventions.
#[derive(Debug, Clone)]
pub struct BmclapiMirror {
    base_url: String,
    priority: i32,
    max_concurrency: usize,
    custom_prefix_rewrites: Vec<(String, String)>,
}

impl Default for BmclapiMirror {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BMCLAPI_BASE_URL.to_string(),
            priority: 100,
            max_concurrency: 16,
            custom_prefix_rewrites: Vec::new(),
        }
    }
}

impl BmclapiMirror {
    pub fn new(priority: i32, max_concurrency: usize) -> Self {
        Self {
            priority,
            max_concurrency: max_concurrency.max(1),
            ..Self::default()
        }
    }

    /// Overrides the BMCLAPI base URL (e.g. for local `axum` mock servers in tests).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Registers an additional upstream prefix rewrite rule (used by local mock server tests).
    pub fn with_custom_rewrite(
        mut self,
        upstream_prefix: impl Into<String>,
        mirror_prefix: impl Into<String>,
    ) -> Self {
        let from = upstream_prefix.into().trim_end_matches('/').to_string();
        let to = mirror_prefix.into().trim_end_matches('/').to_string();
        self.custom_prefix_rewrites.push((from, to));
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Computes polite exponential backoff on HTTP `429 Too Many Requests`, honoring `Retry-After`
    /// seconds when provided by the mirror.
    pub fn compute_rate_limit_backoff(
        attempt: u32,
        retry_after_header: Option<&str>,
        base_delay: Duration,
    ) -> Duration {
        if let Some(raw) = retry_after_header {
            if let Ok(secs) = raw.trim().parse::<u64>() {
                return Duration::from_secs(secs).min(MAX_429_BACKOFF);
            }
        }
        let shift = attempt.min(5);
        let factor = 1_u32 << shift;
        base_delay.saturating_mul(factor).min(MAX_429_BACKOFF)
    }
}

#[async_trait]
impl DownloadMirror for BmclapiMirror {
    fn id(&self) -> &'static str {
        "bmclapi"
    }

    fn display_name(&self) -> &'static str {
        "BMCLAPI"
    }

    fn priority(&self) -> i32 {
        self.priority
    }

    fn is_official(&self) -> bool {
        false
    }

    fn max_concurrency(&self) -> usize {
        self.max_concurrency
    }

    fn rewrite_url(&self, original_url: &str, _kind: AssetKind) -> Option<String> {
        for (from_prefix, to_prefix) in &self.custom_prefix_rewrites {
            if let Some(suffix) = original_url.strip_prefix(from_prefix.as_str()) {
                if suffix.is_empty() || suffix.starts_with('/') || suffix.starts_with('?') {
                    return Some(format!("{to_prefix}{suffix}"));
                }
            }
        }

        let parsed = url::Url::parse(original_url).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        let host = parsed.host_str()?.to_ascii_lowercase();
        let path = parsed.path();
        let query_suffix = parsed.query().map(|q| format!("?{q}")).unwrap_or_default();
        let base = self.base_url.trim_end_matches('/');

        match host.as_str() {
            // Mojang version manifest, Piston metadata, client/server JARs, and Java runtime manifests
            "launchermeta.mojang.com"
            | "piston-meta.mojang.com"
            | "launcher.mojang.com"
            | "piston-data.mojang.com" => Some(format!("{base}{path}{query_suffix}")),

            // Minecraft resource assets
            "resources.download.minecraft.net" => {
                Some(format!("{base}/assets{path}{query_suffix}"))
            }

            // Minecraft & Fabric Maven libraries
            "libraries.minecraft.net" | "maven.fabricmc.net" | "maven.minecraftforge.net" => {
                Some(format!("{base}/maven{path}{query_suffix}"))
            }

            // Legacy Forge Maven prefix
            "files.minecraftforge.net" => path
                .strip_prefix("/maven")
                .map(|rest| format!("{base}/maven{rest}{query_suffix}")),

            // Fabric loader metadata API
            "meta.fabricmc.net" => Some(format!("{base}/fabric-meta{path}{query_suffix}")),

            // NeoForge Maven repository
            "maven.neoforged.net" => {
                let normalized = path.strip_prefix("/releases").unwrap_or(path);
                Some(format!("{base}/maven{normalized}{query_suffix}"))
            }

            // authlib-injector distribution mirror
            "authlib-injector.yushi.moe" => Some(format!(
                "{base}/mirrors/authlib-injector{path}{query_suffix}"
            )),

            _ => None,
        }
    }
}

/// Immutable snapshot of an enabled mirror for a download attempt, carrying its independent
/// [`CancellationToken`] and concurrency [`Semaphore`].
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

struct MirrorRegistryInner {
    entries: BTreeMap<String, RegisteredMirrorEntry>,
    priority_order: Vec<String>,
}

/// Thread-safe registry of download mirrors supporting hot enable/disable with per-mirror
/// independent [`CancellationToken`]s (INV-08).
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
    /// Creates an empty registry (useful for custom mirror configurations in tests).
    pub fn empty() -> Self {
        Self {
            inner: RwLock::new(MirrorRegistryInner {
                entries: BTreeMap::new(),
                priority_order: Vec::new(),
            }),
        }
    }

    /// Builds a registry populated with `BmclapiMirror` and `MojangOfficialMirror` from `MirrorSettings`.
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

    /// Registers or replaces a mirror implementation.
    pub fn register(&self, mirror: Arc<dyn DownloadMirror>, enabled: bool) {
        self.register_with_priority(mirror, enabled, None);
    }

    /// Registers or replaces a mirror implementation with an optional priority override.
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

    /// Dynamically enables or disables a mirror by ID (`"bmclapi"`, `"mojang"`, etc.).
    ///
    /// - Disabling an active mirror **immediately cancels only that mirror's `CancellationToken`**,
    ///   aborting its in-flight HTTP streams without touching other mirrors.
    /// - Re-enabling a disabled mirror issues a fresh `CancellationToken`.
    /// - Returns `true` if the mirror ID exists in the registry.
    pub fn set_mirror_enabled(&self, mirror_id: &str, enabled: bool) -> bool {
        let Ok(mut guard) = self.inner.write() else {
            return false;
        };
        let Some(entry) = guard.entries.get_mut(mirror_id) else {
            return false;
        };

        if entry.enabled && !enabled {
            entry.enabled = false;
            entry.cancel_token.cancel();
        } else if !entry.enabled && enabled {
            entry.cancel_token = CancellationToken::new();
            entry.enabled = true;
        }
        true
    }

    /// Applies updated [`MirrorSettings`] from `config.toml` at runtime.
    pub fn apply_settings(&self, settings: &MirrorSettings) {
        if let Ok(mut guard) = self.inner.write() {
            guard.priority_order = settings.priority_order.clone();
            if let Some(bmcl) = guard.entries.get_mut("bmclapi") {
                bmcl.priority_override = Some(settings.bmclapi.priority);
                if bmcl.enabled && !settings.bmclapi.enabled {
                    bmcl.enabled = false;
                    bmcl.cancel_token.cancel();
                } else if !bmcl.enabled && settings.bmclapi.enabled {
                    bmcl.cancel_token = CancellationToken::new();
                    bmcl.enabled = true;
                }
            }
            if let Some(mojang) = guard.entries.get_mut("mojang") {
                mojang.priority_override = Some(settings.mojang.priority);
                if mojang.enabled && !settings.mojang.enabled {
                    mojang.enabled = false;
                    mojang.cancel_token.cancel();
                } else if !mojang.enabled && settings.mojang.enabled {
                    mojang.cancel_token = CancellationToken::new();
                    mojang.enabled = true;
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmclapi_rewrites_mojang_assets_libraries_fabric_and_neoforge_urls() {
        let mirror = BmclapiMirror::default();

        assert_eq!(
            mirror.rewrite_url(
                "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json",
                AssetKind::Manifest
            ),
            Some("https://bmclapi2.bangbang93.com/mc/game/version_manifest_v2.json".to_string())
        );
        assert_eq!(
            mirror.rewrite_url(
                "https://piston-data.mojang.com/v1/objects/abcdef/client.jar",
                AssetKind::ClientJar
            ),
            Some("https://bmclapi2.bangbang93.com/v1/objects/abcdef/client.jar".to_string())
        );
        assert_eq!(
            mirror.rewrite_url(
                "https://resources.download.minecraft.net/ab/abcdef123456",
                AssetKind::Asset
            ),
            Some("https://bmclapi2.bangbang93.com/assets/ab/abcdef123456".to_string())
        );
        assert_eq!(
            mirror.rewrite_url(
                "https://libraries.minecraft.net/com/mojang/brigadier/1.0.18/brigadier-1.0.18.jar",
                AssetKind::Library
            ),
            Some(
                "https://bmclapi2.bangbang93.com/maven/com/mojang/brigadier/1.0.18/brigadier-1.0.18.jar"
                    .to_string()
            )
        );
        assert_eq!(
            mirror.rewrite_url(
                "https://meta.fabricmc.net/v2/versions/loader/1.21.1",
                AssetKind::LoaderMeta
            ),
            Some(
                "https://bmclapi2.bangbang93.com/fabric-meta/v2/versions/loader/1.21.1".to_string()
            )
        );
        assert_eq!(
            mirror.rewrite_url(
                "https://maven.fabricmc.net/net/fabricmc/fabric-loader/0.16.10/fabric-loader-0.16.10.jar",
                AssetKind::Library
            ),
            Some(
                "https://bmclapi2.bangbang93.com/maven/net/fabricmc/fabric-loader/0.16.10/fabric-loader-0.16.10.jar"
                    .to_string()
            )
        );
        assert_eq!(
            mirror.rewrite_url(
                "https://maven.neoforged.net/releases/net/neoforged/neoforge/21.1.72/neoforge-21.1.72-installer.jar",
                AssetKind::LoaderMeta
            ),
            Some(
                "https://bmclapi2.bangbang93.com/maven/net/neoforged/neoforge/21.1.72/neoforge-21.1.72-installer.jar"
                    .to_string()
            )
        );
        // Third-party Modrinth CDN URLs are not rewritten by BMCLAPI.
        assert_eq!(
            mirror.rewrite_url(
                "https://cdn.modrinth.com/data/AABBCC/versions/1/mod.jar",
                AssetKind::Mod
            ),
            None
        );
    }

    #[test]
    fn disabling_mirror_cancels_only_its_own_token_and_reenabling_refreshes_it() {
        let registry = MirrorRegistry::default();
        let bmcl_token = registry
            .mirror_cancel_token("bmclapi")
            .expect("bmclapi registered");
        let mojang_token = registry
            .mirror_cancel_token("mojang")
            .expect("mojang registered");

        assert!(!bmcl_token.is_cancelled());
        assert!(!mojang_token.is_cancelled());

        assert!(registry.set_mirror_enabled("bmclapi", false));
        assert!(bmcl_token.is_cancelled());
        assert!(!mojang_token.is_cancelled());

        let active = registry.active_snapshots();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].mirror.id(), "mojang");

        assert!(registry.set_mirror_enabled("bmclapi", true));
        let refreshed_bmcl_token = registry
            .mirror_cancel_token("bmclapi")
            .expect("bmclapi token");
        assert!(!refreshed_bmcl_token.is_cancelled());
        assert_eq!(registry.active_snapshots().len(), 2);
    }
}
