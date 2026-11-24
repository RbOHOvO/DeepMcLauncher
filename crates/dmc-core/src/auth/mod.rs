//! Offline, Microsoft, and Yggdrasil login and launch authentication.

pub mod manager;
pub mod microsoft;
pub mod offline;
pub mod yggdrasil;

use std::future::Future;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::{Client, ClientBuilder, RequestBuilder, Response};
use serde::de::DeserializeOwned;
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use crate::error::{DmcError, DmcResult};
use crate::types::{AccountKind, AccountRecord, RedactedSecret};

pub use manager::AuthManager;
pub use microsoft::{MicrosoftAuthProvider, MicrosoftEndpoints, MicrosoftLoginOutcome};
pub use offline::OfflineAuthProvider;
pub use yggdrasil::YggdrasilAuthProvider;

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

fn credential_key(account: &AccountRecord, expected: AccountKind) -> DmcResult<&str> {
    check_account_kind(account, expected)?;
    account
        .cred_key
        .as_deref()
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| DmcError::auth_failed("账号缺少凭据，请重新登录。"))
}

fn check_account_kind(account: &AccountRecord, expected: AccountKind) -> DmcResult<()> {
    if account.kind == expected {
        Ok(())
    } else {
        Err(DmcError::auth_failed("账号类型与登录方式不匹配。"))
    }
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

async fn json<T: DeserializeOwned>(response: Response, stage: &str) -> DmcResult<T> {
    response
        .json()
        .await
        .map_err(|_| DmcError::auth_failed(format!("{stage}返回的数据格式有误。")))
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
