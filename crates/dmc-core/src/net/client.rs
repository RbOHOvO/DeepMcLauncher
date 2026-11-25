//! 统一 HTTP 传输客户端（`NetClient`），集成代理、可选 DoH `dns_resolver` 与全局带宽限速器。
//! Unified `reqwest` HTTP transport client integrating proxy, DoH DNS resolver, and rate limiting.

use std::fmt;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use reqwest::{Client, ClientBuilder, Proxy};
use serde::de::DeserializeOwned;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::doh::DohResolverState;
use crate::net::proxy::build_reqwest_proxy;
use crate::types::{NetworkSettings, ProxyKind};

pub use crate::net::doh::{DohConfig, DEFAULT_DOH_JSON_ENDPOINT};
pub use crate::net::limiter::BandwidthLimiter;
pub use crate::net::proxy::{
    normalize_polite_user_agent, redact_url_userinfo, sanitize_reqwest_error, ProxyCredentials,
    DEFAULT_USER_AGENT_PREFIX,
};

/// Default HTTP connect timeout.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default overall HTTP request timeout for metadata/JSON calls.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Unified HTTP transport client shared by downloader, auth, Java installer, and content search.
#[derive(Clone)]
pub struct NetClient {
    http: Client,
    user_agent: String,
    connect_timeout: Duration,
    request_timeout: Duration,
    doh: DohResolverState,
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
        let apply_proxy = |mut b: ClientBuilder| -> DmcResult<ClientBuilder> {
            match settings.proxy_kind {
                ProxyKind::Direct => Ok(b.no_proxy()),
                ProxyKind::System => Ok(b),
                ProxyKind::Http | ProxyKind::Socks5 => {
                    let proxy = build_reqwest_proxy(
                        settings.proxy_kind,
                        settings.proxy_host.as_deref(),
                        settings.proxy_port,
                        proxy_creds,
                    )?;
                    b = b.proxy(proxy);
                    Ok(b)
                }
            }
        };

        // Bootstrap client resolves the DoH server itself via native OS DNS (preventing recursion).
        let bootstrap_http = apply_proxy(
            Client::builder()
                .user_agent(&user_agent)
                .connect_timeout(connect_timeout),
        )?
        .build()
        .map_err(|err| sanitize_reqwest_error("Failed to initialize DoH bootstrap client", &err))?;

        let doh = DohResolverState::new(DohConfig::from_network_settings(settings), bootstrap_http);

        let http = apply_proxy(
            Client::builder()
                .user_agent(&user_agent)
                .connect_timeout(connect_timeout)
                .dns_resolver(Arc::new(doh.clone())),
        )?
        .build()
        .map_err(|err| sanitize_reqwest_error("Failed to initialize HTTP client", &err))?;

        Ok(Self {
            http,
            user_agent,
            connect_timeout,
            request_timeout,
            doh,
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

        let make_proxy = || {
            Proxy::all(proxy_url).map_err(|_| {
                let masked = redact_url_userinfo(proxy_url);
                DmcError::invalid_params(format!("Failed to configure proxy URL: {masked}"))
            })
        };

        let ua = normalize_polite_user_agent(user_agent.unwrap_or(""));
        let bootstrap_http = Client::builder()
            .user_agent(&ua)
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .proxy(make_proxy()?)
            .build()
            .map_err(|err| sanitize_reqwest_error("Failed to build proxied HTTP client", &err))?;

        let doh = DohResolverState::new(DohConfig::default(), bootstrap_http);
        let http = Client::builder()
            .user_agent(&ua)
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .proxy(make_proxy()?)
            .dns_resolver(Arc::new(doh.clone()))
            .build()
            .map_err(|err| sanitize_reqwest_error("Failed to build proxied HTTP client", &err))?;

        Ok(Self {
            http,
            user_agent: ua,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            doh,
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
        self.doh.config()
    }

    /// Updates DoH configuration at runtime, clearing cached entries when configuration changes.
    pub fn set_doh_config(&self, config: DohConfig) {
        self.doh.set_config(config);
    }

    /// One-click switch back to the operating system's native DNS resolver, clearing cached DoH entries.
    pub async fn switch_to_system_dns(&self) {
        self.doh.switch_to_system_dns().await;
    }

    /// Resolves IPv4 `A` records via the configured JSON DoH endpoint when DoH is enabled.
    pub async fn resolve_via_doh(
        &self,
        domain: &str,
        cancel: &CancellationToken,
    ) -> DmcResult<Vec<Ipv4Addr>> {
        self.doh.resolve_ipv4(domain, cancel).await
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
