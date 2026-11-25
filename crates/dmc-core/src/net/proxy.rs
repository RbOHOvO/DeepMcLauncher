//! 代理配置、礼貌 User-Agent 规范化与 URL 账密脱敏辅助（`dmc_core::net::proxy`）。
//! Proxy setup, polite BMCLAPI User-Agent normalization, and credential-safe URL/error scrubbing.

use std::fmt;

use reqwest::Proxy;

use crate::error::{DmcError, DmcResult};
use crate::types::{ProxyKind, RedactedSecret};

/// Default polite User-Agent prefix required by BMCLAPI and upstream APIs.
pub const DEFAULT_USER_AGENT_PREFIX: &str = "DeepMinecraft/";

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

pub(crate) fn build_reqwest_proxy(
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
