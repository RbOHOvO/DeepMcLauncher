//! 三类玩家账号登录与启动前令牌鉴权中心（`dmc_core::auth`）。
//!
//! 统一封装 **离线登录（`offline`）**、**微软正版双模式登录（`microsoft`）** 与 **外置皮肤站登录（`yggdrasil`）**：
//! - 所有访问令牌、刷新令牌与口令均由 `RedactedSecret` 包裹并存入加密凭据库，绝不以明文落入 `config.toml`（`INV-04`）；
//! - 严禁硬编码微软真实 `Client ID`，未配置时离线与外置模式仍 100% 独立可用（`INV-01`）；
//! - 按规范化 `cred_key` 分桶加异步刷新锁（`KeyedRefreshLocks`），多账号并发启动互不阻塞，且鉴权响应流式限额 `2 MiB` 防内存打爆。

/// 多账号解析与鉴权提供方调度。
pub mod manager;
/// 微软正版浏览器与设备码登录。
pub mod microsoft;
/// 本地离线角色登录。
pub mod offline;
/// 外置皮肤站发现与账号登录。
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

/// 多账号认证分发器。
pub use manager::AuthManager;
/// 微软正版登录提供方及端点。
pub use microsoft::{MicrosoftAuthProvider, MicrosoftEndpoints, MicrosoftLoginOutcome};
/// 离线账号提供方。
pub use offline::OfflineAuthProvider;
/// 外置皮肤站认证提供方。
pub use yggdrasil::YggdrasilAuthProvider;

/// 解码各类鉴权 JSON 响应体的最大内存上限（`2 MiB`），防止恶意或异常网关返回超大响应拖垮内存。
pub const MAX_AUTH_JSON_BYTES: usize = 2 * 1024 * 1024;

/// 预配置用户代理与礼貌 `User-Agent` 的 `reqwest::ClientBuilder` 工厂回调签名。
pub type AuthClientBuilderFactory = Arc<dyn Fn() -> DmcResult<ClientBuilder> + Send + Sync>;

/// 持久保存在加密凭据库（`credentials.enc`）中的账号私密令牌载荷。
#[derive(Debug, Clone)]
pub enum AuthCredentials {
    /// 微软正版账号令牌包（含 Minecraft 访问令牌、OAuth 刷新令牌及过期秒级时间戳）。
    Microsoft {
        /// Minecraft Java 版角色 UUID。
        profile_id: uuid::Uuid,
        /// 角色当前显示名称。
        username: String,
        /// Minecraft 访问令牌（受脱敏包装保护）。
        access_token: RedactedSecret,
        /// 微软 OAuth 刷新令牌（受脱敏包装保护）。
        refresh_token: RedactedSecret,
        /// Minecraft 访问令牌过期的 Unix 秒级时间戳。
        expires_at: i64,
    },
    /// Yggdrasil 外置皮肤站账号令牌包（绑定皮肤站 API 根地址与选定角色）。
    Yggdrasil {
        /// 规范化后的皮肤站 Yggdrasil API 根地址。
        api_url: Url,
        /// 选定角色的 UUID。
        profile_id: uuid::Uuid,
        /// 选定角色的名称。
        username: String,
        /// 外置登录 `accessToken`（受脱敏包装保护）。
        access_token: RedactedSecret,
        /// 与服务端配对的 `clientToken`（受脱敏包装保护）。
        client_token: RedactedSecret,
    },
}

/// 对接底层加密凭据保险箱与全局脱敏注册表的存取抽象。
///
/// 实现方在 `save` 时须以单次原子事务写入凭据，并同步将新令牌注册到全局 `Redactor`（`INV-04`）。
#[async_trait]
pub trait AuthCredentialStore: Send + Sync {
    /// 按规范化 `key` 读取并解密账号凭据；不存在时返回 `Ok(None)`。
    async fn load(&self, key: &str) -> DmcResult<Option<AuthCredentials>>;
    /// 按规范化 `key` 原子保存账号凭据并注册脱敏词条。
    async fn save(&self, key: &str, credentials: &AuthCredentials) -> DmcResult<()>;
}

/// 按账号 `cred_key` 分桶的异步互斥锁表：同一账号并发启动时串行复用刷新结果，不同账号之间完全并行互不阻塞。
#[derive(Clone, Default)]
pub(crate) struct KeyedRefreshLocks {
    table: Arc<Mutex<HashMap<String, Weak<AsyncMutex<()>>>>>,
}

impl KeyedRefreshLocks {
    /// 获取规范化凭据键独享的异步锁。
    pub(crate) async fn lock(&self, normalized_cred_key: &str) -> OwnedMutexGuard<()> {
        let mutex = {
            let mut guards = self.table.lock().unwrap_or_else(|e| e.into_inner());
            // 顺手清理已无任何持锁/等锁协程的 `Weak` 空槽，避免长期运行后 `HashMap` 无限膨胀。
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

/// 校验并去除首尾空白，将原始 `cred_key` 规范化为无空白、无控制字符的存储键名。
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

/// 校验代理凭据键位于独立的 `proxy:<id>` 命名空间。
pub(crate) fn normalize_proxy_cred_key(raw: &str) -> DmcResult<&str> {
    let key = normalize_cred_key(raw)?;
    if key.strip_prefix("proxy:").is_some_and(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    }) {
        Ok(key)
    } else {
        Err(DmcError::invalid_params("代理凭据键必须为 proxy:<id>。"))
    }
}

/// 裁剪并校验显式指定的微软 OAuth 客户端 ID。
pub(crate) fn normalize_microsoft_client_id(raw: &str) -> DmcResult<&str> {
    let id = raw.trim();
    if id.is_empty() || id.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(DmcError::invalid_params("微软登录 Client ID 无效。"));
    }
    Ok(id)
}

/// 在持久化到 `config.toml` 前原地规范化 `account.cred_key`（去除首尾空白并校验合法性）。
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

/// 按用户的网络配置（HTTP/SOCKS5 代理、代理账密与礼貌 `User-Agent`）预构造鉴权专用 `reqwest::ClientBuilder`。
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
    // 鉴权请求一律关闭自动重定向与 Referer 头，防止 Bearer 令牌或外置 API 跳转过程中意外泄露给跨域节点。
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

/// 按上限流式读取鉴权响应体。
pub(super) async fn read_bytes_bounded(
    mut response: Response,
    max_bytes: usize,
    net_err_msg: &str,
    too_large_msg: &str,
) -> DmcResult<Vec<u8>> {
    // 先检 `Content-Length` 快速拦截，再逐 chunk 累计核验实际字节数，防御伪造头或无头无限流撑爆内存。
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

/// 在字节上限内反序列化鉴权 JSON 响应。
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
