//! 可选 JSON DNS-over-HTTPS（DoH）解析器，直接接入 `reqwest::dns::Resolve` 传输层并支持代理域名绕过。
//!
//! 用于缓解部分网络环境下 Mojang/生态域名的本地 DNS 污染，同时守住两条关键边界：
//! - **`bypass_host` 防死锁与防内网泄露**：配置的代理主机名与 `localhost` 直接走系统 DNS，绝不发往公网 DoH；
//! - **严格尊重回退开关**：当 `fallback_to_system_dns = false` 且 DoH 返回空 `A` 记录时直接报错，绝不静默穿透回系统 DNS。

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::proxy::{redact_url_userinfo, sanitize_reqwest_error};
use crate::types::{NetworkSettings, ProxyKind};

/// 默认国内友好的 RFC 8427 JSON 格式 DoH 解析端点（阿里公共 DNS）。
pub const DEFAULT_DOH_JSON_ENDPOINT: &str = "https://dns.alidns.com/resolve";

/// DoH 内存 TTL 缓存的最大域名条数上限，满额时优先淘汰已过期或最早过期的记录。
const MAX_DOH_CACHE_ENTRIES: usize = 512;

/// DNS-over-HTTPS（DoH）运行时配置，支持超时控制与失败回退系统 DNS 开关。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DohConfig {
    /// 是否启用 JSON DoH 解析。
    pub enabled: bool,
    /// RFC 8427 JSON DoH 查询端点 URL。
    pub endpoint_url: String,
    /// 单次 DoH 查询超时毫秒数（最低钳制为 200ms）。
    pub timeout_ms: u64,
    /// DoH 请求失败或无 `A` 记录时是否允许回退到操作系统原生 DNS。
    pub fallback_to_system_dns: bool,
}

impl Default for DohConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint_url: DEFAULT_DOH_JSON_ENDPOINT.to_string(),
            timeout_ms: 3_000,
            fallback_to_system_dns: true,
        }
    }
}

impl DohConfig {
    /// 从全局 `NetworkSettings` 提取并填充默认端点的 `DohConfig`。
    pub fn from_network_settings(settings: &NetworkSettings) -> Self {
        let endpoint = settings
            .doh_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_DOH_JSON_ENDPOINT)
            .to_string();
        Self {
            enabled: settings.doh_enabled,
            endpoint_url: endpoint,
            ..Self::default()
        }
    }
}

pub(crate) fn proxy_bypass_host(settings: &NetworkSettings) -> Option<String> {
    if !matches!(settings.proxy_kind, ProxyKind::Http | ProxyKind::Socks5) {
        return None;
    }
    settings
        .proxy_host
        .as_deref()
        .map(str::trim)
        .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
        .filter(|h| !h.is_empty())
        .map(str::to_ascii_lowercase)
}

#[derive(Debug, Deserialize)]
struct DohJsonResponse {
    #[serde(rename = "Status", default)]
    status: u32,
    #[serde(rename = "Answer", default)]
    answer: Vec<DohJsonAnswer>,
}

#[derive(Debug, Deserialize)]
struct DohJsonAnswer {
    #[serde(rename = "type")]
    record_type: u16,
    data: String,
    #[serde(rename = "TTL", default = "default_doh_ttl")]
    ttl: u64,
}

const fn default_doh_ttl() -> u64 {
    60
}

#[derive(Debug, Clone)]
struct CachedDohEntry {
    addrs: Vec<Ipv4Addr>,
    expires_at: Instant,
}

/// Shared stateful DoH configuration, hot-swappable bootstrap client, proxy bypass host, and TTL cache.
#[derive(Clone)]
pub(crate) struct DohResolverState {
    bootstrap_http: Arc<RwLock<Client>>,
    config: Arc<RwLock<DohConfig>>,
    bypass_host: Arc<RwLock<Option<String>>>,
    cache: Arc<Mutex<HashMap<String, CachedDohEntry>>>,
}

impl Default for DohResolverState {
    fn default() -> Self {
        Self::new(DohConfig::default(), Client::new(), None)
    }
}

impl DohResolverState {
    pub(crate) fn new(
        config: DohConfig,
        bootstrap_http: Client,
        bypass_host: Option<String>,
    ) -> Self {
        Self {
            bootstrap_http: Arc::new(RwLock::new(bootstrap_http)),
            config: Arc::new(RwLock::new(config)),
            bypass_host: Arc::new(RwLock::new(
                bypass_host.map(|h| h.trim().to_ascii_lowercase()),
            )),
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(crate) fn config(&self) -> DohConfig {
        self.config.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub(crate) fn set_config(&self, config: DohConfig) {
        let changed = if let Ok(mut guard) = self.config.write() {
            let diff = *guard != config;
            *guard = config;
            diff
        } else {
            true
        };
        if changed {
            self.clear_cache();
        }
    }

    pub(crate) fn reconfigure(
        &self,
        config: DohConfig,
        bootstrap_http: Client,
        bypass_host: Option<String>,
    ) {
        *self
            .bootstrap_http
            .write()
            .unwrap_or_else(|e| e.into_inner()) = bootstrap_http;
        *self.bypass_host.write().unwrap_or_else(|e| e.into_inner()) =
            bypass_host.map(|h| h.trim().to_ascii_lowercase());
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = config;
        self.clear_cache();
    }

    pub(crate) fn is_bypass_host(&self, domain: &str) -> bool {
        if domain.eq_ignore_ascii_case("localhost") {
            return true;
        }
        self.bypass_host
            .read()
            .ok()
            .and_then(|g| g.as_deref().map(|b| b.eq_ignore_ascii_case(domain)))
            .unwrap_or(false)
    }

    pub(crate) fn clear_cache(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
    }

    pub(crate) async fn switch_to_system_dns(&self) {
        if let Ok(mut guard) = self.config.write() {
            guard.enabled = false;
        }
        self.clear_cache();
    }

    pub(crate) async fn resolve_ipv4(
        &self,
        domain: &str,
        cancel: &CancellationToken,
    ) -> DmcResult<Vec<Ipv4Addr>> {
        let cfg = self.config();
        // 未启用 DoH，或目标域名正是本机回环 / 用户代理主机本身时，直接交由系统 DNS 解析，防死锁与泄露。
        if !cfg.enabled || self.is_bypass_host(domain) {
            return Ok(Vec::new());
        }
        if let Ok(ip) = domain.parse::<Ipv4Addr>() {
            return Ok(vec![ip]);
        }

        {
            let now = Instant::now();
            if let Ok(mut cache) = self.cache.lock() {
                if let Some(entry) = cache.get(domain) {
                    if now < entry.expires_at {
                        return Ok(entry.addrs.clone());
                    }
                    cache.remove(domain);
                }
            }
        }

        let mut endpoint = match url::Url::parse(&cfg.endpoint_url) {
            Ok(u) => u,
            Err(_) => {
                if cfg.fallback_to_system_dns {
                    return Ok(Vec::new());
                }
                return Err(DmcError::invalid_params(format!(
                    "Invalid DoH endpoint URL: {}",
                    redact_url_userinfo(&cfg.endpoint_url)
                )));
            }
        };
        endpoint
            .query_pairs_mut()
            .append_pair("name", domain)
            .append_pair("type", "A");

        let bootstrap = self
            .bootstrap_http
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let req_fut = bootstrap
            .get(endpoint)
            .header(reqwest::header::ACCEPT, "application/dns-json")
            .timeout(Duration::from_millis(cfg.timeout_ms.max(200)))
            .send();

        let resp_res = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(DmcError::cancelled("DoH resolution cancelled."));
            }
            r = req_fut => r,
        };

        let resp = match resp_res {
            Ok(resp) => resp,
            Err(err) => {
                if cfg.fallback_to_system_dns {
                    tracing::warn!("DoH query failed for {domain}, falling back to system DNS");
                    return Ok(Vec::new());
                }
                return Err(sanitize_reqwest_error(
                    "DoH resolution request failed",
                    &err,
                ));
            }
        };

        if !resp.status().is_success() {
            if cfg.fallback_to_system_dns {
                return Ok(Vec::new());
            }
            return Err(DmcError::network(format!(
                "DoH endpoint returned HTTP {}",
                resp.status().as_u16()
            )));
        }

        let json_res = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(DmcError::cancelled("DoH resolution cancelled."));
            }
            r = resp.json::<DohJsonResponse>() => r,
        };

        let parsed = match json_res {
            Ok(p) => p,
            Err(err) => {
                if cfg.fallback_to_system_dns {
                    tracing::warn!("Invalid DoH JSON payload for {domain}, falling back to OS DNS");
                    return Ok(Vec::new());
                }
                return Err(sanitize_reqwest_error("Invalid DoH JSON payload", &err));
            }
        };

        if parsed.status != 0 {
            if cfg.fallback_to_system_dns {
                return Ok(Vec::new());
            }
            return Err(DmcError::network(format!(
                "DoH DNS error status {} for {domain}",
                parsed.status
            )));
        }

        let mut addrs = Vec::new();
        let mut min_ttl = 300_u64;
        for ans in parsed.answer {
            if ans.record_type == 1 {
                if let Ok(ip) = ans.data.trim().parse::<Ipv4Addr>() {
                    addrs.push(ip);
                    min_ttl = min_ttl.min(ans.ttl.clamp(10, 3_600));
                }
            }
        }

        // 若仅返回 AAAA 等非 IPv4 记录导致 `addrs` 为空：仅在允许回退时走系统 DNS，否则必须报错防止 DNS 泄露。
        if addrs.is_empty() {
            if cfg.fallback_to_system_dns {
                return Ok(Vec::new());
            }
            return Err(DmcError::network(format!(
                "DoH returned no IPv4 A records for {domain} and fallback_to_system_dns is disabled"
            )));
        }

        let now = Instant::now();
        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|_, v| now < v.expires_at);
            if cache.len() >= MAX_DOH_CACHE_ENTRIES && !cache.contains_key(domain) {
                if let Some(oldest_key) = cache
                    .iter()
                    .min_by_key(|(_, v)| v.expires_at)
                    .map(|(k, _)| k.clone())
                {
                    cache.remove(&oldest_key);
                }
            }
            cache.insert(
                domain.to_string(),
                CachedDohEntry {
                    addrs: addrs.clone(),
                    expires_at: now + Duration::from_secs(min_ttl),
                },
            );
        }

        Ok(addrs)
    }
}

impl Resolve for DohResolverState {
    fn resolve(&self, name: Name) -> Resolving {
        let state = self.clone();
        let domain = name.as_str().to_string();
        Box::pin(async move {
            if !state.is_bypass_host(&domain) && state.config().enabled {
                match state.resolve_ipv4(&domain, &CancellationToken::new()).await {
                    Ok(ips) if !ips.is_empty() => {
                        let addrs: Vec<SocketAddr> = ips
                            .into_iter()
                            .map(|ip| SocketAddr::new(IpAddr::V4(ip), 0))
                            .collect();
                        return Ok(Box::new(addrs.into_iter()) as Addrs);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        return Err(Box::new(std::io::Error::other(err.message))
                            as Box<dyn std::error::Error + Send + Sync>);
                    }
                }
            }

            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((domain.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();
            Ok(Box::new(resolved.into_iter()) as Addrs)
        })
    }
}
