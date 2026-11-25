//! 官方源（`MojangOfficialMirror`）与国内公益镜像（`BmclapiMirror`）URL 路由重写实现。
//! Concrete `DownloadMirror` strategies for Mojang Official and BMCLAPI URL rewriting & 429 backoff.

use std::time::Duration;

use async_trait::async_trait;

use crate::traits::DownloadMirror;
use crate::types::AssetKind;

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
        Self::new(10, 16)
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
        matches!(parsed.scheme(), "http" | "https").then(|| original_url.to_string())
    }
}

/// BMCLAPI domestic mirror (`id = "bmclapi"`, `priority = 100`).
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

    /// Computes polite exponential backoff on HTTP `429 Too Many Requests`, honoring `Retry-After`.
    pub fn compute_rate_limit_backoff(
        attempt: u32,
        retry_after_header: Option<&str>,
        base_delay: Duration,
    ) -> Duration {
        if let Some(secs) = retry_after_header.and_then(|r| r.trim().parse::<u64>().ok()) {
            return Duration::from_secs(secs).min(MAX_429_BACKOFF);
        }
        let factor = 1_u32 << attempt.min(5);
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
            "launchermeta.mojang.com"
            | "piston-meta.mojang.com"
            | "launcher.mojang.com"
            | "piston-data.mojang.com" => Some(format!("{base}{path}{query_suffix}")),
            "resources.download.minecraft.net" => {
                Some(format!("{base}/assets{path}{query_suffix}"))
            }
            "libraries.minecraft.net" | "maven.fabricmc.net" | "maven.minecraftforge.net" => {
                Some(format!("{base}/maven{path}{query_suffix}"))
            }
            "files.minecraftforge.net" => path
                .strip_prefix("/maven")
                .map(|rest| format!("{base}/maven{rest}{query_suffix}")),
            "meta.fabricmc.net" => Some(format!("{base}/fabric-meta{path}{query_suffix}")),
            "maven.neoforged.net" => {
                let normalized = path.strip_prefix("/releases").unwrap_or(path);
                Some(format!("{base}/maven{normalized}{query_suffix}"))
            }
            "authlib-injector.yushi.moe" => Some(format!(
                "{base}/mirrors/authlib-injector{path}{query_suffix}"
            )),
            _ => None,
        }
    }
}
