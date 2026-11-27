//! 统一 HTTP 传输客户端（`NetClient`），支持写盘前预构建校验与写盘后无失败原子热切换。
//!
//! 玩家在运行时修改代理、`User-Agent`、DoH 或下载限速时，上层先调用 `prepare_network_rebuild` 在落盘前把所有可能失败的
//! `reqwest::Client` 构建与参数校验走完；待 `config.toml` 原子落盘成功后，再调用无失败的 `apply_network_rebuild`
//! 一次性替换内部 `RwLock` 句柄，彻底根除「磁盘已存新配置、内存仍跑旧代理」的脑裂问题。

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
use crate::net::proxy::{build_reqwest_proxy, redact_url_for_diagnostics};
use crate::types::{NetworkSettings, ProxyKind};

/// DNS-over-HTTPS 配置与默认端点。
pub use crate::net::doh::{DohConfig, DEFAULT_DOH_JSON_ENDPOINT};
/// 客户端共享的带宽限制器。
pub use crate::net::limiter::BandwidthLimiter;
/// 代理配置及网络诊断脱敏接口。
pub use crate::net::proxy::{
    normalize_polite_user_agent, redact_url_userinfo, sanitize_reqwest_error, ProxyCredentials,
    DEFAULT_USER_AGENT_PREFIX,
};

/// 默认 TCP/TLS 建连超时（10 秒）。
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// 元数据与 JSON 接口的默认整包请求超时（30 秒）。
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// `config.toml` 写盘前预先构建并校验完毕的传输层热替换包，交由 `NetClient::apply_network_rebuild` 无失败提交。
pub struct PreparedNetworkRebuild {
    http: Client,
    bootstrap_http: Client,
    proxy: ActiveProxy,
    user_agent: String,
    doh_config: DohConfig,
    bypass_host: Option<String>,
    speed_limit_bps: Option<u64>,
}

#[derive(Clone)]
enum ActiveProxy {
    Direct,
    System,
    Custom(Box<Proxy>),
}

/// 下载器、加载器清单解析与外围工具共享的统一 HTTP 传输客户端。
#[derive(Clone)]
pub struct NetClient {
    initial_http: Client,
    active_http: Arc<RwLock<Client>>,
    active_proxy: Arc<RwLock<ActiveProxy>>,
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

fn resolve_active_proxy(
    settings: &NetworkSettings,
    proxy_creds: Option<&ProxyCredentials>,
) -> DmcResult<ActiveProxy> {
    match settings.proxy_kind {
        ProxyKind::Direct => Ok(ActiveProxy::Direct),
        ProxyKind::System => Ok(ActiveProxy::System),
        ProxyKind::Http | ProxyKind::Socks5 => {
            Ok(ActiveProxy::Custom(Box::new(build_reqwest_proxy(
                settings.proxy_kind,
                settings.proxy_host.as_deref(),
                settings.proxy_port,
                proxy_creds,
            )?)))
        }
    }
}

fn apply_active_proxy(builder: ClientBuilder, proxy: &ActiveProxy) -> ClientBuilder {
    match proxy {
        ActiveProxy::Direct => builder.no_proxy(),
        ActiveProxy::System => builder,
        ActiveProxy::Custom(proxy) => builder.proxy((**proxy).clone()),
    }
}

fn configure_base_builder(ua: &str, timeout: Duration, proxy: &ActiveProxy) -> ClientBuilder {
    let builder = Client::builder()
        .user_agent(ua)
        .connect_timeout(timeout)
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(16)
        .pool_idle_timeout(Duration::from_secs(90));
    apply_active_proxy(builder, proxy)
}

impl NetClient {
    /// 根据 `NetworkSettings` 与可选的解密代理凭据创建默认超时的 `NetClient`。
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

    /// 使用自定义建连超时与整包请求超时构造 `NetClient`。
    pub fn with_timeouts(
        settings: &NetworkSettings,
        proxy_creds: Option<&ProxyCredentials>,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> DmcResult<Self> {
        let user_agent = normalize_polite_user_agent(&settings.user_agent);
        let proxy = resolve_active_proxy(settings, proxy_creds)?;
        let bootstrap_http = configure_base_builder(&user_agent, connect_timeout, &proxy)
            .build()
            .map_err(|err| {
                sanitize_reqwest_error("Failed to initialize DoH bootstrap client", &err)
            })?;

        let doh = DohResolverState::new(
            DohConfig::from_network_settings(settings),
            bootstrap_http,
            proxy_bypass_host(settings),
        );

        let http = configure_base_builder(&user_agent, connect_timeout, &proxy)
            .dns_resolver(Arc::new(doh.clone()))
            .build()
            .map_err(|err| sanitize_reqwest_error("Failed to initialize HTTP client", &err))?;

        Ok(Self {
            initial_http: http.clone(),
            active_http: Arc::new(RwLock::new(http)),
            active_proxy: Arc::new(RwLock::new(proxy)),
            user_agent: Arc::new(RwLock::new(user_agent)),
            connect_timeout,
            request_timeout,
            doh,
            limiter: Arc::new(BandwidthLimiter::new(settings.speed_limit_bytes_per_sec)),
        })
    }

    /// 在写盘前预构建并校验新的 `reqwest::Client` 与 DoH 引导客户端；复用同一份 `DohResolverState` 引用以便写盘后原地切换。
    pub fn prepare_network_rebuild(
        &self,
        settings: &NetworkSettings,
        proxy_creds: Option<&ProxyCredentials>,
    ) -> DmcResult<PreparedNetworkRebuild> {
        settings.validate()?;
        let user_agent = normalize_polite_user_agent(&settings.user_agent);
        let proxy = resolve_active_proxy(settings, proxy_creds)?;
        // DoH 引导客户端不挂载自定义 DNS 解析器，避免解析 DoH 端点自身域名时发生死锁递归。
        let bootstrap_http = configure_base_builder(&user_agent, self.connect_timeout, &proxy)
            .build()
            .map_err(|err| {
                sanitize_reqwest_error("Failed to rebuild DoH bootstrap client", &err)
            })?;

        let http = configure_base_builder(&user_agent, self.connect_timeout, &proxy)
            .dns_resolver(Arc::new(self.doh.clone()))
            .build()
            .map_err(|err| sanitize_reqwest_error("Failed to rebuild HTTP client", &err))?;

        Ok(PreparedNetworkRebuild {
            http,
            bootstrap_http,
            proxy,
            user_agent,
            doh_config: DohConfig::from_network_settings(settings),
            bypass_host: proxy_bypass_host(settings),
            speed_limit_bps: settings.speed_limit_bytes_per_sec,
        })
    }

    /// 在 `config.toml` 落盘成功后无失败地原子替换内部 HTTP 客户端、UA、DoH 与全局限速配额。
    pub fn apply_network_rebuild(&self, prepared: PreparedNetworkRebuild) {
        self.doh.reconfigure(
            prepared.doh_config,
            prepared.bootstrap_http,
            prepared.bypass_host,
        );
        *self.active_http.write().unwrap_or_else(|e| e.into_inner()) = prepared.http;
        *self.active_proxy.write().unwrap_or_else(|e| e.into_inner()) = prepared.proxy;
        *self.user_agent.write().unwrap_or_else(|e| e.into_inner()) = prepared.user_agent;
        self.limiter
            .set_limit_bytes_per_sec(prepared.speed_limit_bps);
    }

    /// 从完整代理 URL（`http://...` 或 `socks5://...`）直接构建 `NetClient`；任何报错均先遮蔽内嵌账密。
    pub fn from_proxy_url(proxy_url: &str, user_agent: Option<&str>) -> DmcResult<Self> {
        let masked = redact_url_userinfo(proxy_url);
        let parsed = url::Url::parse(proxy_url)
            .map_err(|_| DmcError::invalid_params(format!("Invalid proxy URL: {masked}")))?;
        if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") {
            return Err(DmcError::invalid_params(format!(
                "Unsupported proxy scheme in URL: {masked}"
            )));
        }
        let Some(host_str) = parsed.host_str() else {
            return Err(DmcError::invalid_params(format!(
                "Missing proxy host in URL: {masked}"
            )));
        };
        let bypass = Some(host_str.trim_matches(['[', ']']).to_ascii_lowercase());
        let proxy = Proxy::all(proxy_url).map_err(|_| {
            DmcError::invalid_params(format!("Failed to configure proxy URL: {masked}"))
        })?;
        let ua = normalize_polite_user_agent(user_agent.unwrap_or(""));
        let bootstrap_http = Client::builder()
            .user_agent(&ua)
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .proxy(proxy.clone())
            .build()
            .map_err(|err| sanitize_reqwest_error("Failed to build proxied HTTP client", &err))?;
        let doh = DohResolverState::new(DohConfig::default(), bootstrap_http, bypass);
        let http = Client::builder()
            .user_agent(&ua)
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .proxy(proxy.clone())
            .dns_resolver(Arc::new(doh.clone()))
            .build()
            .map_err(|err| sanitize_reqwest_error("Failed to build proxied HTTP client", &err))?;

        Ok(Self {
            initial_http: http.clone(),
            active_http: Arc::new(RwLock::new(http)),
            active_proxy: Arc::new(RwLock::new(ActiveProxy::Custom(Box::new(proxy)))),
            user_agent: Arc::new(RwLock::new(ua)),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            doh,
            limiter: Arc::new(BandwidthLimiter::default()),
        })
    }

    /// 按当前热生效的代理、DoH 解析器与礼貌 `User-Agent` 派生带自定义读超时和重定向策略的 `reqwest::Client`。
    pub fn build_http_client_with(
        &self,
        read_timeout: Option<Duration>,
        redirect_policy: reqwest::redirect::Policy,
    ) -> DmcResult<Client> {
        let ua = self.user_agent();
        let proxy = self
            .active_proxy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut builder = apply_active_proxy(
            Client::builder()
                .user_agent(&ua)
                .connect_timeout(self.connect_timeout)
                .redirect(redirect_policy)
                .dns_resolver(Arc::new(self.doh.clone())),
            &proxy,
        );
        if let Some(timeout) = read_timeout {
            builder = builder.read_timeout(timeout);
        }
        builder
            .build()
            .map_err(|err| sanitize_reqwest_error("Failed to build derived HTTP client", &err))
    }

    /// 返回初始 `reqwest::Client` 借用（供无需跨生命周期热切换的短调用兼容使用）；长生命周期热切换请用 `current_http`。
    pub fn http(&self) -> &Client {
        &self.initial_http
    }

    /// 获取当前最新热生效的 `reqwest::Client` 句柄（内部连接池通过 `Arc` 共享，克隆为 O(1)）。
    pub fn current_http(&self) -> Client {
        self.active_http
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 返回当前生效的规范化礼貌 `User-Agent` 字符串。
    pub fn user_agent(&self) -> String {
        self.user_agent
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 返回元数据/JSON 请求的默认整包超时时间。
    pub fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    /// 返回全局共享的 `BandwidthLimiter` 引用。
    pub fn limiter(&self) -> &Arc<BandwidthLimiter> {
        &self.limiter
    }

    /// 读取当前生效的 DoH 配置快照。
    pub fn doh_config(&self) -> DohConfig {
        self.doh.config()
    }

    /// 运行时更新 DoH 配置；若配置发生变化则自动清空旧 DNS 缓存。
    pub fn set_doh_config(&self, config: DohConfig) {
        self.doh.set_config(config);
    }

    /// 一键切回操作系统原生 DNS 解析器，并立即清空 DoH 内存缓存。
    pub async fn switch_to_system_dns(&self) {
        self.doh.switch_to_system_dns().await;
    }

    /// 当 DoH 启用时通过 JSON DoH 接口解析指定域名的 IPv4 `A` 记录（命中 `bypass_host` 或未启用时返回空列表）。
    pub async fn resolve_via_doh(
        &self,
        domain: &str,
        cancel: &CancellationToken,
    ) -> DmcResult<Vec<Ipv4Addr>> {
        self.doh.resolve_ipv4(domain, cancel).await
    }

    /// 使用当前热生效的 HTTP 客户端执行支持取消与全局限速的 GET 请求并返回原始字节。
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
                redact_url_for_diagnostics(url),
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

    /// 执行支持取消与全局限速的 GET 请求并将响应体反序列化为 JSON 类型 `T`。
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
