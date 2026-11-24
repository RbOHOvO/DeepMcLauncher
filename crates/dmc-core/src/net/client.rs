use std::collections::HashMap;
use std::fmt;
use std::net::Ipv4Addr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::{Client, Proxy};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::types::{NetworkSettings, ProxyKind, RedactedSecret};

/// Default polite User-Agent prefix required by BMCLAPI and upstream APIs.
pub const DEFAULT_USER_AGENT_PREFIX: &str = "DeepMinecraft/";

/// Default Mainland-friendly JSON DNS-over-HTTPS endpoint (RFC 8427 JSON format).
pub const DEFAULT_DOH_JSON_ENDPOINT: &str = "https://dns.alidns.com/resolve";

/// Default HTTP connect timeout.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default overall HTTP request timeout for metadata/JSON calls.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Ephemeral proxy authentication credentials retrieved from `credentials.enc`.
///
/// Secrets are wrapped in [`RedactedSecret`] so `Debug` never leaks plaintext.
#[derive(Clone)]
pub struct ProxyCredentials {
    pub username: String,
    pub password: RedactedSecret,
}

impl ProxyCredentials {
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            password: RedactedSecret::new(password),
        }
    }
}

impl fmt::Debug for ProxyCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyCredentials")
            .field("username", &"<REDACTED:proxy_user>")
            .field("password", &self.password)
            .finish()
    }
}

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

/// Async token-bucket global bandwidth limiter shared across all download workers.
#[derive(Debug)]
pub struct BandwidthLimiter {
    rate_bytes_per_sec: RwLock<Option<u64>>,
    bucket: Mutex<TokenBucketState>,
}

#[derive(Debug)]
struct TokenBucketState {
    available_tokens: f64,
    last_refill: Instant,
}

impl Default for BandwidthLimiter {
    fn default() -> Self {
        Self::new(None)
    }
}

impl BandwidthLimiter {
    pub fn new(limit_bytes_per_sec: Option<u64>) -> Self {
        let normalized = limit_bytes_per_sec.filter(|&r| r > 0);
        let initial_burst = normalized.map_or(0.0, Self::burst_capacity);
        Self {
            rate_bytes_per_sec: RwLock::new(normalized),
            bucket: Mutex::new(TokenBucketState {
                available_tokens: initial_burst,
                last_refill: Instant::now(),
            }),
        }
    }

    /// Updates or disables (`None` / `Some(0)`) the global download speed limit on the fly.
    pub fn set_limit_bytes_per_sec(&self, limit_bytes_per_sec: Option<u64>) {
        let normalized = limit_bytes_per_sec.filter(|&r| r > 0);
        if let Ok(mut guard) = self.rate_bytes_per_sec.write() {
            *guard = normalized;
        }
    }

    pub fn limit_bytes_per_sec(&self) -> Option<u64> {
        self.rate_bytes_per_sec.read().ok().and_then(|g| *g)
    }

    fn burst_capacity(rate: u64) -> f64 {
        ((rate as f64) * 0.25).max(16_384.0)
    }

    /// Consumes `bytes` from the global token bucket, sleeping asynchronously if needed
    /// while respecting `cancel`. Fast-paths with zero locking when unlimited.
    pub async fn acquire(&self, bytes: usize, cancel: &CancellationToken) -> DmcResult<()> {
        if bytes == 0 {
            return Ok(());
        }
        let Some(initial_rate) = self.limit_bytes_per_sec() else {
            return Ok(());
        };
        if initial_rate == 0 {
            return Ok(());
        }

        let mut remaining = bytes as f64;
        while remaining > 0.0 {
            if cancel.is_cancelled() {
                return Err(DmcError::cancelled(
                    "Download cancelled during rate limit wait.",
                ));
            }
            let Some(rate) = self.limit_bytes_per_sec() else {
                return Ok(());
            };
            let rate_f = rate as f64;
            let burst = Self::burst_capacity(rate);
            let step = remaining.min(burst);

            let wait_duration = {
                let mut state = self.bucket.lock().await;
                let now = Instant::now();
                let elapsed = now.duration_since(state.last_refill).as_secs_f64();
                state.last_refill = now;
                state.available_tokens = (state.available_tokens + elapsed * rate_f).min(burst);

                if state.available_tokens >= step {
                    state.available_tokens -= step;
                    remaining -= step;
                    None
                } else {
                    let deficit = step - state.available_tokens;
                    state.available_tokens = 0.0;
                    remaining -= step;
                    Some(Duration::from_secs_f64(deficit / rate_f))
                }
            };

            if let Some(wait) = wait_duration {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        return Err(DmcError::cancelled("Download cancelled during rate limit wait."));
                    }
                    _ = tokio::time::sleep(wait) => {}
                }
            }
        }
        Ok(())
    }
}

/// Scrubs any `userinfo` credentials embedded in URLs (using the last `@` in the authority
/// component so passwords containing `@` are 100% masked, honoring INV-04).
pub fn redact_url_userinfo(input: &str) -> String {
    let Some(scheme_sep) = input.find("://") else {
        return input.to_string();
    };
    let authority_start = scheme_sep + 3;
    let rest = &input[authority_start..];
    let authority_end_rel = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end_rel];

    let Some(last_at) = authority.rfind('@') else {
        return input.to_string();
    };

    let mut out = String::with_capacity(input.len() + 16);
    out.push_str(&input[..authority_start]);
    out.push_str("<REDACTED:proxy_auth>@");
    out.push_str(&authority[last_at + 1..]);
    out.push_str(&rest[authority_end_rel..]);
    out
}

/// Normalizes a configured `User-Agent` string so it always carries a polite, non-empty
/// `DeepMinecraft/<version>` identifier compliant with BMCLAPI requirements.
pub fn normalize_polite_user_agent(configured: &str) -> String {
    let trimmed: String = configured
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if trimmed.is_empty() {
        format!("{DEFAULT_USER_AGENT_PREFIX}{}", env!("CARGO_PKG_VERSION"))
    } else if trimmed.starts_with(DEFAULT_USER_AGENT_PREFIX) {
        trimmed
    } else {
        format!(
            "{DEFAULT_USER_AGENT_PREFIX}{} ({trimmed})",
            env!("CARGO_PKG_VERSION")
        )
    }
}

/// Converts a `reqwest::Error` into a redacted `DmcError` guaranteed never to leak URL credentials.
pub fn sanitize_reqwest_error(context: &str, err: &reqwest::Error) -> DmcError {
    let status_part = err
        .status()
        .map(|s| format!("HTTP {}", s.as_u16()))
        .unwrap_or_else(|| {
            if err.is_timeout() {
                "timeout".to_string()
            } else if err.is_connect() {
                "connection failed".to_string()
            } else {
                "transport error".to_string()
            }
        });

    let safe_url = err
        .url()
        .map(|u| redact_url_userinfo(u.as_str()))
        .unwrap_or_default();

    let msg = if safe_url.is_empty() {
        format!("{context}: {status_part}")
    } else {
        format!("{context} ({safe_url}): {status_part}")
    };
    DmcError::network(redact_url_userinfo(&msg))
}

/// Unified HTTP transport client shared by downloader, auth, Java installer, and content search.
#[derive(Clone)]
pub struct NetClient {
    http: Client,
    user_agent: String,
    connect_timeout: Duration,
    request_timeout: Duration,
    doh: Arc<RwLock<DohConfig>>,
    doh_cache: Arc<Mutex<HashMap<String, CachedDohEntry>>>,
    limiter: Arc<BandwidthLimiter>,
}

impl fmt::Debug for NetClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetClient")
            .field("user_agent", &self.user_agent)
            .field("connect_timeout", &self.connect_timeout)
            .field("request_timeout", &self.request_timeout)
            .field("doh", &self.doh_config())
            .field("speed_limit_bps", &self.limiter.limit_bytes_per_sec())
            .finish()
    }
}

impl NetClient {
    /// Builds a `NetClient` from [`NetworkSettings`] and optional decrypted [`ProxyCredentials`].
    pub fn new(
        settings: &NetworkSettings,
        proxy_creds: Option<&ProxyCredentials>,
    ) -> DmcResult<Self> {
        Self::with_timeouts(
            settings,
            proxy_creds,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_REQUEST_TIMEOUT,
        )
    }

    /// Builds a `NetClient` with explicit connect and request timeouts.
    pub fn with_timeouts(
        settings: &NetworkSettings,
        proxy_creds: Option<&ProxyCredentials>,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> DmcResult<Self> {
        let user_agent = normalize_polite_user_agent(&settings.user_agent);
        let mut builder = Client::builder()
            .user_agent(&user_agent)
            .connect_timeout(connect_timeout);

        match settings.proxy_kind {
            ProxyKind::Direct => {
                builder = builder.no_proxy();
            }
            ProxyKind::System => {}
            ProxyKind::Http | ProxyKind::Socks5 => {
                let proxy = build_reqwest_proxy(
                    settings.proxy_kind,
                    settings.proxy_host.as_deref(),
                    settings.proxy_port,
                    proxy_creds,
                )?;
                builder = builder.proxy(proxy);
            }
        }

        let http = builder
            .build()
            .map_err(|err| sanitize_reqwest_error("Failed to initialize HTTP client", &err))?;

        Ok(Self {
            http,
            user_agent,
            connect_timeout,
            request_timeout,
            doh: Arc::new(RwLock::new(DohConfig::from_network_settings(settings))),
            doh_cache: Arc::new(Mutex::new(HashMap::new())),
            limiter: Arc::new(BandwidthLimiter::new(settings.speed_limit_bytes_per_sec)),
        })
    }

    /// Builds a `NetClient` from a proxy URL string (`http://...` or `socks5://...`),
    /// redacting any embedded credentials in error messages.
    pub fn from_proxy_url(proxy_url: &str, user_agent: Option<&str>) -> DmcResult<Self> {
        let parsed = url::Url::parse(proxy_url).map_err(|_| {
            let masked = redact_url_userinfo(proxy_url);
            DmcError::invalid_params(format!("Invalid proxy URL: {masked}"))
        })?;

        let scheme = parsed.scheme();
        if !matches!(scheme, "http" | "https" | "socks5" | "socks5h") {
            let masked = redact_url_userinfo(proxy_url);
            return Err(DmcError::invalid_params(format!(
                "Unsupported proxy scheme in URL: {masked}"
            )));
        }
        if parsed.host_str().is_none() {
            let masked = redact_url_userinfo(proxy_url);
            return Err(DmcError::invalid_params(format!(
                "Missing proxy host in URL: {masked}"
            )));
        }

        let proxy = Proxy::all(proxy_url).map_err(|_| {
            let masked = redact_url_userinfo(proxy_url);
            DmcError::invalid_params(format!("Failed to configure proxy URL: {masked}"))
        })?;

        let ua = normalize_polite_user_agent(user_agent.unwrap_or(""));
        let http = Client::builder()
            .user_agent(&ua)
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .proxy(proxy)
            .build()
            .map_err(|err| sanitize_reqwest_error("Failed to build proxied HTTP client", &err))?;

        Ok(Self {
            http,
            user_agent: ua,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            doh: Arc::new(RwLock::new(DohConfig::default())),
            doh_cache: Arc::new(Mutex::new(HashMap::new())),
            limiter: Arc::new(BandwidthLimiter::default()),
        })
    }

    pub fn http(&self) -> &Client {
        &self.http
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    pub fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    pub fn limiter(&self) -> &Arc<BandwidthLimiter> {
        &self.limiter
    }

    pub fn doh_config(&self) -> DohConfig {
        self.doh.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// Updates DoH configuration at runtime.
    pub fn set_doh_config(&self, config: DohConfig) {
        if let Ok(mut guard) = self.doh.write() {
            *guard = config;
        }
    }

    /// One-click switch back to the operating system's native DNS resolver, clearing cached DoH entries.
    pub async fn switch_to_system_dns(&self) {
        if let Ok(mut guard) = self.doh.write() {
            guard.enabled = false;
        }
        self.doh_cache.lock().await.clear();
    }

    /// Resolves IPv4 `A` records via the configured JSON DoH endpoint when DoH is enabled.
    /// Returns an empty `Vec` when DoH is disabled so callers seamlessly use system DNS.
    pub async fn resolve_via_doh(
        &self,
        domain: &str,
        cancel: &CancellationToken,
    ) -> DmcResult<Vec<Ipv4Addr>> {
        let cfg = self.doh_config();
        if !cfg.enabled {
            return Ok(Vec::new());
        }
        if let Ok(ip) = domain.parse::<Ipv4Addr>() {
            return Ok(vec![ip]);
        }

        {
            let cache = self.doh_cache.lock().await;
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

        let req_fut = self
            .http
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
            let mut cache = self.doh_cache.lock().await;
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

    /// Performs a cancellable GET request returning raw bytes (applying rate limiting).
    pub async fn get_bytes(&self, url: &str, cancel: &CancellationToken) -> DmcResult<Bytes> {
        let req_fut = self.http.get(url).timeout(self.request_timeout).send();

        let resp = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(DmcError::cancelled("HTTP GET cancelled."));
            }
            res = req_fut => res.map_err(|e| sanitize_reqwest_error("HTTP GET failed", &e))?,
        };

        if !resp.status().is_success() {
            return Err(DmcError::network(format!(
                "HTTP GET ({}) returned status {}",
                redact_url_userinfo(url),
                resp.status().as_u16()
            )));
        }

        let bytes = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(DmcError::cancelled("HTTP body read cancelled."));
            }
            b = resp.bytes() => b.map_err(|e| sanitize_reqwest_error("HTTP body read failed", &e))?,
        };

        self.limiter.acquire(bytes.len(), cancel).await?;
        Ok(bytes)
    }

    /// Performs a cancellable GET request and deserializes the JSON body.
    pub async fn get_json<T: DeserializeOwned>(
        &self,
        url: &str,
        cancel: &CancellationToken,
    ) -> DmcResult<T> {
        let bytes = self.get_bytes(url, cancel).await?;
        serde_json::from_slice(&bytes).map_err(DmcError::from)
    }
}

impl Default for NetClient {
    fn default() -> Self {
        Self::new(&NetworkSettings::default(), None)
            .expect("default NetworkSettings must produce a valid NetClient")
    }
}

fn build_reqwest_proxy(
    kind: ProxyKind,
    host: Option<&str>,
    port: Option<u16>,
    creds: Option<&ProxyCredentials>,
) -> DmcResult<Proxy> {
    let raw_host = host
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| DmcError::invalid_params("Proxy host is required when proxy is enabled."))?;
    let port = port.filter(|&p| p > 0).ok_or_else(|| {
        DmcError::invalid_params("Valid proxy port is required when proxy is enabled.")
    })?;

    if raw_host.contains('@') || raw_host.contains("://") {
        return Err(DmcError::invalid_params(
            "Proxy host must be a hostname or IP without scheme or embedded credentials.",
        ));
    }

    let scheme = match kind {
        ProxyKind::Http => "http",
        ProxyKind::Socks5 => "socks5h",
        ProxyKind::Direct | ProxyKind::System => unreachable!("handled by caller"),
    };

    let formatted_host = if raw_host.contains(':') && !raw_host.starts_with('[') {
        format!("[{raw_host}]")
    } else {
        raw_host.to_string()
    };

    let base_url = format!("{scheme}://{formatted_host}:{port}");
    let mut proxy = Proxy::all(&base_url)
        .map_err(|_| DmcError::invalid_params(format!("Invalid proxy endpoint: {base_url}")))?;

    if let Some(c) = creds {
        proxy = proxy.basic_auth(&c.username, c.password.expose_secret());
    }
    Ok(proxy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_is_always_polite_and_bmclapi_compliant() {
        assert!(normalize_polite_user_agent("").starts_with("DeepMinecraft/"));
        assert!(normalize_polite_user_agent("   \r\n").starts_with("DeepMinecraft/"));
        assert_eq!(
            normalize_polite_user_agent("DeepMinecraft/0.1.0"),
            "DeepMinecraft/0.1.0"
        );
        let custom = normalize_polite_user_agent("CustomBuild");
        assert!(custom.starts_with("DeepMinecraft/"));
        assert!(custom.contains("(CustomBuild)"));
    }

    #[test]
    fn proxy_url_redaction_masks_passwords_containing_at_symbol() {
        // TV-03: password itself contains '@' and ':'!
        let tricky = "http://alice:p@ss:w@rd!@proxy.internal:8080/v1/test";
        let scrubbed = redact_url_userinfo(tricky);
        assert_eq!(
            scrubbed,
            "http://<REDACTED:proxy_auth>@proxy.internal:8080/v1/test"
        );
        assert!(!scrubbed.contains("p@ss"));
        assert!(!scrubbed.contains("w@rd"));
        assert!(!scrubbed.contains("alice"));

        let err = NetClient::from_proxy_url("invalid_scheme://bob:s3cr@t@127.0.0.1:1080", None)
            .expect_err("invalid scheme must fail");
        assert!(!err.message.contains("s3cr@t"));
        assert!(!err.message.contains("bob"));
        assert!(err.message.contains("<REDACTED:proxy_auth>"));

        let creds = ProxyCredentials::new("bob", "super_s3cr@t_pass");
        let debug_str = format!("{creds:?}");
        assert!(!debug_str.contains("super_s3cr@t_pass"));
        assert!(!debug_str.contains("bob"));
    }

    #[tokio::test]
    async fn token_bucket_rate_limiter_throttles_and_supports_cancel() {
        // Rate = 20 KiB/s, initial burst = 16 KiB -> acquiring 32 KiB needs ~0.8s wait.
        let limiter = BandwidthLimiter::new(Some(20 * 1024));
        let cancel = CancellationToken::new();

        let start = Instant::now();
        limiter
            .acquire(24 * 1024, &cancel)
            .await
            .expect("acquire within rate limit");
        assert!(start.elapsed() >= Duration::from_millis(250));

        // Cancel during wait must abort immediately.
        let cancel_soon = CancellationToken::new();
        let cancel_trigger = cancel_soon.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            cancel_trigger.cancel();
        });
        let err = limiter
            .acquire(256 * 1024, &cancel_soon)
            .await
            .expect_err("must cancel");
        assert_eq!(err.code, crate::error::ErrorCode::Cancelled);
    }

    #[tokio::test]
    async fn doh_json_resolver_and_one_click_system_dns_switch_work() {
        use axum::routing::get;
        use axum::{Json, Router};

        let app = Router::new().route(
            "/resolve",
            get(|| async {
                Json(serde_json::json!({
                    "Status": 0,
                    "Answer": [
                        { "name": "piston-meta.mojang.com.", "type": 5, "TTL": 120, "data": "alias.mojang.com." },
                        { "name": "alias.mojang.com.", "type": 1, "TTL": 60, "data": "203.0.113.42" }
                    ]
                }))
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind DoH mock");
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let settings = NetworkSettings {
            doh_enabled: true,
            doh_url: Some(format!("http://{addr}/resolve")),
            ..NetworkSettings::default()
        };
        let client = NetClient::new(&settings, None).expect("build client");
        let cancel = CancellationToken::new();

        let ips = client
            .resolve_via_doh("piston-meta.mojang.com", &cancel)
            .await
            .expect("resolve via DoH");
        assert_eq!(ips, vec![Ipv4Addr::new(203, 0, 113, 42)]);

        // One-click switch back to OS system DNS disables DoH and clears cache.
        client.switch_to_system_dns().await;
        assert!(!client.doh_config().enabled);
        let after_switch = client
            .resolve_via_doh("piston-meta.mojang.com", &cancel)
            .await
            .expect("system DNS passthrough");
        assert!(after_switch.is_empty());

        srv.abort();
    }
}
