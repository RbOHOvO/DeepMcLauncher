//! 可选 JSON DoH（DNS-over-HTTPS）解析、TTL 内存缓存与一键切回操作系统 DNS。
//! Optional DNS-over-HTTPS (DoH) JSON resolver, TTL cache, and one-click fallback to OS DNS.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::client::{redact_url_userinfo, sanitize_reqwest_error};
use crate::types::NetworkSettings;

/// Default Mainland-friendly JSON DNS-over-HTTPS endpoint (RFC 8427 JSON format).
pub const DEFAULT_DOH_JSON_ENDPOINT: &str = "https://dns.alidns.com/resolve";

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

/// Shared stateful DoH configuration and in-memory TTL cache owned by [`crate::net::NetClient`].
#[derive(Clone, Default)]
pub(crate) struct DohResolverState {
    config: Arc<RwLock<DohConfig>>,
    cache: Arc<Mutex<HashMap<String, CachedDohEntry>>>,
}

impl DohResolverState {
    pub(crate) fn new(config: DohConfig) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(crate) fn config(&self) -> DohConfig {
        self.config.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub(crate) fn set_config(&self, config: DohConfig) {
        if let Ok(mut guard) = self.config.write() {
            *guard = config;
        }
    }

    pub(crate) async fn switch_to_system_dns(&self) {
        if let Ok(mut guard) = self.config.write() {
            guard.enabled = false;
        }
        self.cache.lock().await.clear();
    }

    pub(crate) async fn resolve_ipv4(
        &self,
        http: &Client,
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
            let cache = self.cache.lock().await;
            if let Some(entry) = cache.get(domain) {
                if Instant::now() < entry.expires_at {
                    return Ok(entry.addrs.clone());
                }
            }
        }

        let mut endpoint = url::Url::parse(&cfg.endpoint_url).map_err(|_| {
            DmcError::invalid_params(format!(
                "Invalid DoH endpoint URL: {}",
                redact_url_userinfo(&cfg.endpoint_url)
            ))
        })?;
        endpoint
            .query_pairs_mut()
            .append_pair("name", domain)
            .append_pair("type", "A");

        let req_fut = http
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

        let parsed: DohJsonResponse = resp
            .json()
            .await
            .map_err(|err| sanitize_reqwest_error("Invalid DoH JSON payload", &err))?;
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
            let mut cache = self.cache.lock().await;
            cache.insert(
                domain.to_string(),
                CachedDohEntry {
                    addrs: addrs.clone(),
                    expires_at: Instant::now() + Duration::from_secs(min_ttl),
                },
            );
        }

        Ok(addrs)
    }
}
