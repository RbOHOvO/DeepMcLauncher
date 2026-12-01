//! 官方直连源（`MojangOfficialMirror`）与国内公益加速源（`BmclapiMirror`）URL 路由映射实现。
//!
//! 负责将 Mojang 版本清单、资源对象、Maven 依赖库、Fabric、NeoForge/Forge 及 `authlib-injector`
//! 等上游域名精准改写到镜像加速路径；对不支持镜像的第三方地址（如 Modrinth CDN）返回 `None` 自动交回官方直连，
//! 并提供针对 HTTP `429 Too Many Requests` 的礼貌指数退避算法。

use std::time::Duration;

use async_trait::async_trait;

use crate::traits::DownloadMirror;
use crate::types::AssetKind;

/// BMCLAPI 国内公益镜像默认根地址。
pub const DEFAULT_BMCLAPI_BASE_URL: &str = "https://bmclapi2.bangbang93.com";

/// 遇到 BMCLAPI 返回 HTTP `429` 限流时的基础礼貌退避等待时长（500ms 起步）。
pub const DEFAULT_BMCLAPI_429_BASE_BACKOFF: Duration = Duration::from_millis(500);

/// 单次 HTTP `429` `Retry-After` 或指数退避的最大睡眠上限（10s），防止异常大响应头卡死任务。
pub const MAX_429_BACKOFF: Duration = Duration::from_secs(10);

/// Mojang 及各生态上游官方直连源（`id = "mojang"`，`is_official = true`），作为所有文件的兜底真值源。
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
    /// 使用指定优先级与单源最大并发数构造官方直连源。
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

/// BMCLAPI 国内公益镜像源（`id = "bmclapi"`，默认优先级 `100` 高于官方直连源）。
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
    /// 使用指定优先级与单源最大并发数构造 BMCLAPI 镜像源。
    pub fn new(priority: i32, max_concurrency: usize) -> Self {
        Self {
            priority,
            max_concurrency: max_concurrency.max(1),
            ..Self::default()
        }
    }

    /// 覆盖镜像根地址（供本地 `axum` 模拟服集成测试使用）。
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// 注册自定义上游 URL 前缀改写规则（仅在路径边界 `/`、`?` 或完整匹配时生效，防前缀误命中）。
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

    /// 返回当前生效的 BMCLAPI 镜像根地址。
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// 计算遇到 HTTP `429 Too Many Requests` 时的礼貌等待时长：优先尊重服务端 `Retry-After` 秒数，否则做指数退避并封顶 `MAX_429_BACKOFF`。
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

    fn owns_url(&self, url: &url::Url) -> bool {
        url::Url::parse(&self.base_url).is_ok_and(|base| {
            url.origin() == base.origin()
                && (url.path() == base.path()
                    || url
                        .path()
                        .strip_prefix(base.path().trim_end_matches('/'))
                        .is_some_and(|tail| tail.starts_with('/')))
        })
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

/// Recognize public BMCLAPI hosts even when the registry has no BMCLAPI entry.
pub(super) fn is_bmclapi_host(url: &url::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    if let Some(label) = host.strip_suffix(".bangbang93.com") {
        return label
            .strip_prefix("bmclapi")
            .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
    }
    host == "bmclapi.net" || host.ends_with(".bmclapi.net")
}
