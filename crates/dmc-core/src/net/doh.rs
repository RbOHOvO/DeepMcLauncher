//! 可选 JSON DoH（DNS-over-HTTPS）解析、`reqwest::dns::Resolve` 传输层集成、有界 TTL 缓存与系统 DNS 回退。
//! Optional DNS-over-HTTPS (DoH) JSON resolver wired into `reqwest::dns::Resolve` with bounded TTL cache.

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
use crate::types::NetworkSettings;

/// Default Mainland-friendly JSON DNS-over-HTTPS endpoint (RFC 8427 JSON format).
pub const DEFAULT_DOH_JSON_ENDPOINT: &str = "https://dns.alidns.com/resolve";

/// Maximum cached domain entries in [`DohResolverState`] before evicting expired / oldest items.
const MAX_DOH_CACHE_ENTRIES: usize = 512;

/// DNS-over-HTTPS (DoH) runtime switch with instant fallback to OS system DNS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DohConfig {
    pub enabled: bool,
    pub endpoint_url: String,
    pub timeout_ms: u64,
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

/// Shared stateful DoH configuration, bootstrap HTTP client, and bounded TTL cache.
///
/// Implements [`reqwest::dns::Resolve`] so enabling `doh_enabled` routes actual `NetClient`
/// HTTP connections through JSON DoH while using an OS-DNS `bootstrap_http` client to reach
/// the DoH endpoint itself without self-recursion.
#[derive(Clone)]
pub(crate) struct DohResolverState {
    bootstrap_http: Client,
    config: Arc<RwLock<DohConfig>>,
    cache: Arc<Mutex<HashMap<String, CachedDohEntry>>>,
}

impl Default for DohResolverState {
    fn default() -> Self {
        Self::new(DohConfig::default(), Client::new())
    }
}

impl DohResolverState {
    pub(crate) fn new(config: DohConfig, bootstrap_http: Client) -> Self {
        Self {
            bootstrap_http,
            config: Arc::new(RwLock::new(config)),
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
        if !cfg.enabled {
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

        let req_fut = self
            .bootstrap_http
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

        if !addrs.is_empty() {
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
        }

        Ok(addrs)
    }
}

impl Resolve for DohResolverState {
    fn resolve(&self, name: Name) -> Resolving {
        let state = self.clone();
        let domain = name.as_str().to_string();
        Box::pin(async move {
            if !domain.eq_ignore_ascii_case("localhost") && state.config().enabled {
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
