//! 网络代理凭据读取、命名空间校验与全局脱敏词典注册。

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::auth::{normalize_cred_key, normalize_proxy_cred_key};
use crate::error::DmcResult;
use crate::net::ProxyCredentials;
use crate::security::{CredentialVault, Redactor};
use crate::types::{NetworkSettings, RedactedSecret};

/// 同步读取并注册代理凭据供启动期网络客户端使用。
pub(crate) fn load_proxy_credentials(
    vault: &CredentialVault,
    redactor: &Redactor,
    settings: &NetworkSettings,
) -> DmcResult<Option<ProxyCredentials>> {
    let Some(key) = settings
        .proxy_cred_key
        .as_deref()
        .and_then(proxy_key_for_read)
    else {
        return Ok(None);
    };

    let bundle = vault.get_many([
        format!("{key}:username"),
        format!("{key}:password"),
        key.to_string(),
    ])?;
    parse_proxy_bundle(key, &bundle, redactor)
}

/// 在阻塞池中异步读取并注册代理凭据，避免阻塞 Tokio 工作线程。
pub(crate) async fn load_proxy_credentials_async(
    vault: &CredentialVault,
    redactor: &Redactor,
    settings: &NetworkSettings,
) -> DmcResult<Option<ProxyCredentials>> {
    let Some(key) = settings
        .proxy_cred_key
        .as_deref()
        .and_then(proxy_key_for_read)
    else {
        return Ok(None);
    };

    let bundle = vault
        .get_many_async(vec![
            format!("{key}:username"),
            format!("{key}:password"),
            key.to_string(),
        ])
        .await?;
    parse_proxy_bundle(key, &bundle, redactor)
}

fn proxy_key_for_read(raw: &str) -> Option<&str> {
    let key = normalize_cred_key(raw).ok()?;
    if key.starts_with("proxy:") {
        return normalize_proxy_cred_key(key).ok();
    }
    (!["ai_profile:", "account:", "ms:", "ygg:"]
        .iter()
        .any(|prefix| key.starts_with(prefix)))
    .then_some(key)
}

fn parse_proxy_bundle(
    key: &str,
    bundle: &BTreeMap<String, RedactedSecret>,
    redactor: &Redactor,
) -> DmcResult<Option<ProxyCredentials>> {
    let user_key = format!("{key}:username");
    let pass_key = format!("{key}:password");

    if let (Some(u), Some(p)) = (bundle.get(&user_key), bundle.get(&pass_key)) {
        redactor.try_register_batch(&[
            ("proxy_user", u.expose_secret()),
            ("proxy_auth", p.expose_secret()),
        ])?;
        return Ok(Some(ProxyCredentials::new(
            u.expose_secret(),
            p.expose_secret(),
        )));
    }

    if let Some(raw) = bundle.get(key) {
        #[derive(Deserialize)]
        struct RawProxyCreds {
            username: String,
            password: String,
        }
        if let Ok(parsed) = serde_json::from_str::<RawProxyCreds>(raw.expose_secret()) {
            redactor.try_register_batch(&[
                ("proxy_user", &parsed.username),
                ("proxy_auth", &parsed.password),
            ])?;
            return Ok(Some(ProxyCredentials::new(
                parsed.username,
                parsed.password,
            )));
        }
        if let Some((user, pass)) = raw.expose_secret().split_once(':') {
            redactor.try_register_batch(&[("proxy_user", user), ("proxy_auth", pass)])?;
            return Ok(Some(ProxyCredentials::new(user, pass)));
        }
    }

    Ok(None)
}
