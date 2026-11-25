//! 统一 HTTP 传输客户端（`NetClient`），支持代理/UA/DoH 写盘前预构建与运行时无失败热切换。
//! Unified `reqwest` HTTP transport client with pre-validated hot-swappable proxy, UA, and DoH.

use std::fmt;
use std::net::Ipv4Addr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use bytes::Bytes;
use reqwest::{Client, ClientBuilder, Proxy};
use serde::de::DeserializeOwned;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::doh::{proxy_bypass_host, DohResolverState};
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

/// Pre-built, validated transport bundle produced *before* persisting `config.toml` so applying it
/// in memory after disk commit cannot fail (preventing split-brain state).
pub struct PreparedNetworkRebuild {
    http: Client,
    bootstrap_http: Client,
    user_agent: String,
    doh_config: DohConfig,
    bypass_host: Option<String>,
    speed_limit_bps: Option<u64>,
}

/// Unified HTTP transport client shared by downloader, auth, Java installer, and content search.
#[derive(Clone)]
pub struct NetClient {
    initial_http: Client,
    active_http: Arc<RwLock<Client>>,
    user_agent: Arc<RwLock<String>>,
    connect_timeout: Duration,
    request_timeout: Duration,
    doh: DohResolverState,
    limiter: Arc<BandwidthLimiter>,
}

impl fmt::Debug for NetClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetClient")
            .field("user_agent", &self.user_agent())
            .field("connect_timeout", &self.connect_timeout)
            .field("request_timeout", &self.request_timeout)
            .field("doh", &self.doh_config())
            .field("speed_limit_bps", &self.limiter.limit_bytes_per_sec())
            .finish()
    }
}

fn configure_proxy_builder(
    mut builder: ClientBuilder,
    settings: &NetworkSettings,
    proxy_creds: Option<&ProxyCredentials>,
) -> DmcResult<ClientBuilder> {
    match settings.proxy_kind {
        ProxyKind::Direct => Ok(builder.no_proxy()),
        ProxyKind::System => Ok(builder),
        ProxyKind::Http | ProxyKind::Socks5 => {
            let proxy = build_reqwest_proxy(
                settings.proxy_kind,
                settings.proxy_host.as_deref(),
                settings.proxy_port,
                proxy_creds,
            )?;
            builder = builder.proxy(proxy);
            Ok(builder)
        }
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
        let bootstrap_http = configure_proxy_builder(
            Client::builder()
                .user_agent(&user_agent)
                .connect_timeout(connect_timeout),
            settings,
            proxy_creds,
        )?
        .build()
        .map_err(|err| sanitize_reqwest_error("Failed to initialize DoH bootstrap client", &err))?;

        let doh = DohResolverState::new(
            DohConfig::from_network_settings(settings),
            bootstrap_http,
            proxy_bypass_host(settings),
        );

        let http = configure_proxy_builder(
            Client::builder()
                .user_agent(&user_agent)
                .connect_timeout(connect_timeout)
                .dns_resolver(Arc::new(doh.clone())),
            settings,
            proxy_creds,
        )?
        .build()
        .map_err(|err| sanitize_reqwest_error("Failed to initialize HTTP client", &err))?;

        Ok(Self {
            initial_http: http.clone(),
            active_http: Arc::new(RwLock::new(http)),
            user_agent: Arc::new(RwLock::new(user_agent)),
            connect_timeout,
            request_timeout,
            doh,
            limiter: Arc::new(BandwidthLimiter::new(settings.speed_limit_bytes_per_sec)),
        })
    }

    /// Pre-builds and validates replacement `reqwest::Client` instances for updated [`NetworkSettings`]
    /// before saving `config.toml`, wired to the same live [`DohResolverState`].
    pub fn prepare_network_rebuild(
        &self,
        settings: &NetworkSettings,
        proxy_creds: Option<&ProxyCredentials>,
    ) -> DmcResult<PreparedNetworkRebuild> {
        settings.validate()?;
        let user_agent = normalize_polite_user_agent(&settings.user_agent);
        let bootstrap_http = configure_proxy_builder(
            Client::builder()
                .user_agent(&user_agent)
                .connect_timeout(self.connect_timeout),
            settings,
            proxy_creds,
        )?
        .build()
        .map_err(|err| sanitize_reqwest_error("Failed to rebuild DoH bootstrap client", &err))?;

        let http = configure_proxy_builder(
            Client::builder()
                .user_agent(&user_agent)
                .connect_timeout(self.connect_timeout)
                .dns_resolver(Arc::new(self.doh.clone())),
            settings,
            proxy_creds,
        )?
        .build()
        .map_err(|err| sanitize_reqwest_error("Failed to rebuild HTTP client", &err))?;

        Ok(PreparedNetworkRebuild {
            http,
            bootstrap_http,
            user_agent,
            doh_config: DohConfig::from_network_settings(settings),
            bypass_host: proxy_bypass_host(settings),
            speed_limit_bps: settings.speed_limit_bytes_per_sec,
        })
    }

    /// Infallibly commits a [`PreparedNetworkRebuild`] into this `NetClient` after disk persistence.
    pub fn apply_network_rebuild(&self, prepared: PreparedNetworkRebuild) {
        self.doh.reconfigure(
            prepared.doh_config,
            prepared.bootstrap_http,
            prepared.bypass_host,
        );
        *self.active_http.write().unwrap_or_else(|e| e.into_inner()) = prepared.http;
        *self.user_agent.write().unwrap_or_else(|e| e.into_inner()) = prepared.user_agent;
        self.limiter
            .set_limit_bytes_per_sec(prepared.speed_limit_bps);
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
        let Some(host_str) = parsed.host_str() else {
            let masked = redact_url_userinfo(proxy_url);
            return Err(DmcError::invalid_params(format!(
                "Missing proxy host in URL: {masked}"
            )));
        };
        let bypass = Some(
            host_str
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_ascii_lowercase(),
        );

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

        let doh = DohResolverState::new(DohConfig::default(), bootstrap_http, bypass);
        let http = Client::builder()
            .user_agent(&ua)
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .proxy(make_proxy()?)
            .dns_resolver(Arc::new(doh.clone()))
            .build()
            .map_err(|err| sanitize_reqwest_error("Failed to build proxied HTTP client", &err))?;

        Ok(Self {
            initial_http: http.clone(),
            active_http: Arc::new(RwLock::new(http)),
            user_agent: Arc::new(RwLock::new(ua)),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            doh,
            limiter: Arc::new(BandwidthLimiter::default()),
        })
    }

    /// Returns a borrow of the initial `reqwest::Client` (backward-compatible accessor).
    /// Prefer [`Self::current_http`] for hot-reloaded proxy/UA transport.
    pub fn http(&self) -> &Client {
        &self.initial_http
    }

    /// Returns a clone of the currently active (hot-swappable) `reqwest::Client`.
    pub fn current_http(&self) -> Client {
        self.active_http
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn user_agent(&self) -> String {
        self.user_agent
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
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

    /// Performs a cancellable GET request returning raw bytes using the live hot-swappable client.
    pub async fn get_bytes(&self, url: &str, cancel: &CancellationToken) -> DmcResult<Bytes> {
        let client = self.current_http();
        let req_fut = client.get(url).timeout(self.request_timeout).send();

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
