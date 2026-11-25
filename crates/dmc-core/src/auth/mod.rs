//! Offline, Microsoft, and Yggdrasil login and launch authentication.
//! 三类登录与启动前鉴权：统一规范化 `cred_key`、支持预配代理/UA 客户端工厂、按账号并发刷新锁与有界流式 JSON 解码。

pub mod manager;
pub mod microsoft;
pub mod offline;
pub mod yggdrasil;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::{Client, ClientBuilder, Proxy, RequestBuilder, Response};
use serde::de::DeserializeOwned;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use crate::error::{DmcError, DmcResult};
use crate::types::{AccountKind, AccountRecord, NetworkSettings, ProxyKind, RedactedSecret};

pub use manager::AuthManager;
pub use microsoft::{MicrosoftAuthProvider, MicrosoftEndpoints, MicrosoftLoginOutcome};
pub use offline::OfflineAuthProvider;
pub use yggdrasil::YggdrasilAuthProvider;

/// Maximum response body size (2 MiB) buffered when decoding authentication JSON responses (B7).
pub const MAX_AUTH_JSON_BYTES: usize = 2 * 1024 * 1024;

/// Hook/factory producing a pre-configured `reqwest::ClientBuilder` (e.g. carrying user proxy & UA, A17).
pub type AuthClientBuilderFactory = Arc<dyn Fn() -> DmcResult<ClientBuilder> + Send + Sync>;

#[derive(Debug, Clone)]
pub enum AuthCredentials {
    Microsoft {
        profile_id: uuid::Uuid,
        username: String,
        access_token: RedactedSecret,
        refresh_token: RedactedSecret,
        /// Minecraft access token expiry in Unix seconds.
        expires_at: i64,
    },
    Yggdrasil {
        api_url: Url,
        profile_id: uuid::Uuid,
        username: String,
        access_token: RedactedSecret,
        client_token: RedactedSecret,
    },
}

/// Adapter for the application's encrypted credentials and redaction registry.
/// Save a credential as one atomic replacement and register its token values for redaction.
#[async_trait]
pub trait AuthCredentialStore: Send + Sync {
    async fn load(&self, key: &str) -> DmcResult<Option<AuthCredentials>>;
    async fn save(&self, key: &str, credentials: &AuthCredentials) -> DmcResult<()>;
}

/// Per-account (`cred_key`) async mutex table so slow refreshes on one account never stall others (B3).
#[derive(Clone, Default)]
pub(super) struct KeyedRefreshLocks {
    table: Arc<Mutex<HashMap<String, Weak<AsyncMutex<()>>>>>,
}

impl KeyedRefreshLocks {
    pub(super) async fn lock(&self, normalized_cred_key: &str) -> OwnedMutexGuard<()> {
        let mutex = {
            let mut guards = self.table.lock().unwrap_or_else(|e| e.into_inner());
            guards.retain(|_, weak| weak.strong_count() > 0);
            let slot = guards.entry(normalized_cred_key.to_owned()).or_default();
            match slot.upgrade() {
                Some(existing) => existing,
                None => {
                    let created = Arc::new(AsyncMutex::new(()));
                    *slot = Arc::downgrade(&created);
                    created
                }
            }
        };
        mutex.lock_owned().await
    }
}

/// Validates and trims a raw `cred_key` into its canonical storage key (A18).
pub fn normalize_cred_key(raw: &str) -> DmcResult<&str> {
    if raw.chars().any(|c| c.is_control() && c != '\t') {
        return Err(DmcError::invalid_params(
            "Credential key must not contain control characters",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(DmcError::invalid_params(
            "Credential key must not be empty or contain whitespace/control characters",
        ));
    }
    Ok(trimmed)
}

/// Canonicalizes `account.cred_key` in-place via `trim()` before persisting to `config.toml` (A18).
pub fn normalize_account_cred_key(account: &mut AccountRecord) -> DmcResult<Option<String>> {
    let Some(raw) = account.cred_key.as_deref() else {
        return Ok(None);
    };
    let canonical = normalize_cred_key(raw)?.to_owned();
    account.cred_key = Some(canonical.clone());
    Ok(Some(canonical))
}

fn credential_key(account: &AccountRecord, expected: AccountKind) -> DmcResult<&str> {
    check_account_kind(account, expected)?;
    account
        .cred_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty() && !key.chars().any(char::is_control))
        .ok_or_else(|| DmcError::auth_failed("账号缺少凭据，请重新登录。"))
}

async fn load_credentials_compat(
    store: &dyn AuthCredentialStore,
    account: &AccountRecord,
    normalized_key: &str,
) -> DmcResult<Option<AuthCredentials>> {
    if let Some(found) = store.load(normalized_key).await? {
        return Ok(Some(found));
    }
    if let Some(raw_key) = account
        .cred_key
        .as_deref()
        .filter(|&raw| raw != normalized_key)
    {
        return store.load(raw_key).await;
    }
    Ok(None)
}

fn check_account_kind(account: &AccountRecord, expected: AccountKind) -> DmcResult<()> {
    if account.kind == expected {
        Ok(())
    } else {
        Err(DmcError::auth_failed("账号类型与登录方式不匹配。"))
    }
}

/// Pre-configures a `reqwest::ClientBuilder` with the user's proxy, proxy credentials, and polite
/// `DeepMinecraft/<version>` User-Agent so authentication reuses user proxy settings (A17).
pub fn auth_client_builder_for_network(
    settings: &NetworkSettings,
    proxy_auth: Option<(&str, &RedactedSecret)>,
) -> DmcResult<ClientBuilder> {
    settings.validate()?;
    let trimmed_ua: String = settings
        .user_agent
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let ua = if trimmed_ua.is_empty() {
        format!("DeepMinecraft/{}", env!("CARGO_PKG_VERSION"))
    } else if trimmed_ua.starts_with("DeepMinecraft/") {
        trimmed_ua
    } else {
        format!("DeepMinecraft/{} ({trimmed_ua})", env!("CARGO_PKG_VERSION"))
    };

    let mut builder = Client::builder()
        .user_agent(ua)
        .connect_timeout(Duration::from_secs(15));

    match settings.proxy_kind {
        ProxyKind::Direct => {
            builder = builder.no_proxy();
        }
        ProxyKind::System => {}
        ProxyKind::Http | ProxyKind::Socks5 => {
            let host = settings
                .proxy_host
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .ok_or_else(|| DmcError::invalid_params("Proxy host is required"))?;
            let port = settings
                .proxy_port
                .filter(|&p| p > 0)
                .ok_or_else(|| DmcError::invalid_params("Proxy port is required"))?;
            let scheme = if settings.proxy_kind == ProxyKind::Http {
                "http"
            } else {
                "socks5h"
            };
            let formatted_host = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host.to_owned()
            };
            let proxy_url = format!("{scheme}://{formatted_host}:{port}");
            let mut proxy = Proxy::all(&proxy_url)
                .map_err(|_| DmcError::invalid_params("Invalid proxy endpoint"))?;
            if let Some((username, password)) = proxy_auth {
                proxy = proxy.basic_auth(username, password.expose_secret());
            }
            builder = builder.proxy(proxy);
        }
    }

    Ok(builder)
}

fn auth_client(builder: ClientBuilder) -> DmcResult<Client> {
    builder
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| DmcError::network("无法初始化登录网络客户端。"))
}

fn secure_endpoint(url: &Url) -> bool {
    let loopback = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(domain)) => domain == "localhost",
        None => false,
    };
    (url.scheme() == "https" || (url.scheme() == "http" && loopback))
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

async fn cancellable<T>(
    cancel: &CancellationToken,
    work: impl Future<Output = DmcResult<T>>,
) -> DmcResult<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(DmcError::cancelled("登录已取消。")),
        result = work => result,
    }
}

async fn send(request: RequestBuilder, stage: &str) -> DmcResult<Response> {
    request.send().await.map_err(|error| {
        if error.is_builder() {
            DmcError::auth_failed(format!("{stage}请求无法构建。"))
        } else {
            DmcError::network(format!("{stage}请求失败，请检查网络后重试。"))
        }
    })
}

pub(super) async fn read_bytes_bounded(
    mut response: Response,
    max_bytes: usize,
    net_err_msg: &str,
    too_large_msg: &str,
) -> DmcResult<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(DmcError::auth_failed(too_large_msg));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| DmcError::network(net_err_msg))?
    {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(DmcError::auth_failed(too_large_msg));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(super) async fn json_bounded<T: DeserializeOwned>(
    response: Response,
    max_bytes: usize,
    stage: &str,
) -> DmcResult<T> {
    let bytes = read_bytes_bounded(
        response,
        max_bytes,
        &format!("{stage}响应读取失败，请检查网络后重试。"),
        &format!("{stage}返回的数据体积超出安全上限。"),
    )
    .await?;
    serde_json::from_slice(&bytes)
        .map_err(|_| DmcError::auth_failed(format!("{stage}返回的数据格式有误。")))
}

async fn json<T: DeserializeOwned>(response: Response, stage: &str) -> DmcResult<T> {
    json_bounded(response, MAX_AUTH_JSON_BYTES, stage).await
}

fn unexpected_status(stage: &str, status: reqwest::StatusCode) -> DmcError {
    let message = format!("{stage}失败（HTTP {}）。", status.as_u16());
    if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        DmcError::network(message)
    } else {
        DmcError::auth_failed(message)
    }
}

fn account_uuid(value: &str) -> DmcResult<uuid::Uuid> {
    uuid::Uuid::parse_str(value).map_err(|_| DmcError::auth_failed("角色 UUID 格式有误。"))
}

#[cfg(test)]
mod tests;
