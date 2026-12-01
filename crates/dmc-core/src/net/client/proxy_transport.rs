//! 选择系统或显式代理，并为共享和派生 HTTP 客户端构建传输配置。

use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::{Client, ClientBuilder, Proxy};

use super::{NetClient, DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT};
use crate::error::{DmcError, DmcResult};
use crate::net::doh::{DohConfig, DohResolverState};
use crate::net::limiter::BandwidthLimiter;
use crate::net::proxy::{
    build_reqwest_proxy, normalize_polite_user_agent, redact_url_userinfo, sanitize_reqwest_error,
    ProxyCredentials,
};
use crate::types::{NetworkSettings, ProxyKind};

pub(super) enum ActiveProxy {
    Direct,
    System,
    Custom(Box<Proxy>),
}

pub(super) fn resolve_active_proxy(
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

pub(super) fn configure_base_builder(
    ua: &str,
    timeout: Duration,
    proxy: &ActiveProxy,
) -> ClientBuilder {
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
        let proxy = ActiveProxy::Custom(Box::new(proxy));
        let http = super::HttpClients::new(&ua, DEFAULT_CONNECT_TIMEOUT, &proxy, &doh)?;

        Ok(Self {
            initial_http: http.normal.clone(),
            active_http: Arc::new(RwLock::new(http)),
            active_proxy: Arc::new(RwLock::new(proxy)),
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
        let mut builder = apply_active_proxy(
            Client::builder()
                .user_agent(&ua)
                .connect_timeout(self.connect_timeout)
                .redirect(redirect_policy)
                .dns_resolver(Arc::new(self.doh.clone())),
            &self.active_proxy.read().unwrap_or_else(|e| e.into_inner()),
        );
        if let Some(timeout) = read_timeout {
            builder = builder.read_timeout(timeout);
        }
        builder
            .build()
            .map_err(|err| sanitize_reqwest_error("Failed to build derived HTTP client", &err))
    }
}
