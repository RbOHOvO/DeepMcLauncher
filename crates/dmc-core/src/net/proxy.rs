//! HTTP/SOCKS5 代理构建、礼貌 `User-Agent` 规范化与 URL 凭据脱敏（`dmc_core::net::proxy`）。
//!
//! 负责把用户配置的代理地址与加密保险箱中的账密安全组装为 `reqwest::Proxy`，保证向 BMCLAPI 等公益源发送合规的
//! `DeepMinecraft/<version>` 标识，并在任何网络异常文本生成前剥离 URL 内嵌的用户名与密码（`INV-04`）。

use std::fmt;

use reqwest::Proxy;

use crate::error::{DmcError, DmcResult};
use crate::security::{redact_single_url, redact_urls_in_text};
use crate::types::{ProxyKind, RedactedSecret};

/// 默认礼貌 `User-Agent` 前缀，满足 BMCLAPI 与上游源对客户端身份标识的要求。
pub const DEFAULT_USER_AGENT_PREFIX: &str = "DeepMinecraft/";

/// 从 `credentials.enc` 解密加载的内存态代理认证凭据。
///
/// 密码以 `RedactedSecret` 封装且自定义了 `Debug`，防止日志或调试打印泄露明文账密。
#[derive(Clone)]
pub struct ProxyCredentials {
    /// 代理服务器用户名。
    pub username: String,
    /// 代理服务器密码（受脱敏包装保护）。
    pub password: RedactedSecret,
}

impl ProxyCredentials {
    /// 使用给定的代理用户名与密码构造脱敏保护的 `ProxyCredentials`。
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

/// 遮蔽文本中所有 URL 内嵌的 `userinfo` 账密（按 authority 段最后一个 `@` 切分，兼容含 `@` 的复杂密码）。
///
/// 直接复用 `security::redact_urls_in_text`，确保网络层与全局 5 出口脱敏规则完全同源。
pub fn redact_url_userinfo(input: &str) -> String {
    redact_urls_in_text(input)
}

/// 生成单条 URL 的诊断显示值，遮蔽用户信息并移除查询串和片段。
pub fn redact_url_for_diagnostics(url: &str) -> String {
    let Ok(mut url) = url::Url::parse(url) else {
        return "<REDACTED:invalid_url>".into();
    };
    if !url.has_host() {
        return "<REDACTED:invalid_url>".into();
    }
    url.set_query(None);
    url.set_fragment(None);
    redact_single_url(url.as_str())
}

/// 规范化 `User-Agent`：剔除控制字符防头注入，并强制保留 `DeepMinecraft/<version>` 前缀。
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

/// 将 `reqwest::Error` 转换为脱敏后的 `DmcError`，绝不把代理口令或敏感查询串原样带出。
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
        .map(|u| redact_url_for_diagnostics(u.as_str()))
        .unwrap_or_default();

    let msg = if safe_url.is_empty() {
        format!("{context}: {status_part}")
    } else {
        format!("{context} ({safe_url}): {status_part}")
    };
    DmcError::network(redact_url_userinfo(&msg))
}

/// 基于主机、端口及可选保险箱凭据构造代理。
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

    // 禁止在 config.toml 的 host 字段偷塞 user:pass@ 或协议头，所有口令必须走 credentials.enc。
    if raw_host.contains('@') || raw_host.contains("://") {
        return Err(DmcError::invalid_params(
            "Proxy host must be a hostname or IP without scheme or embedded credentials.",
        ));
    }

    // SOCKS5 选用 socks5h，让目标域名交由远端代理解析，避免本机 DNS 污染导致连接失败。
    let scheme = match kind {
        ProxyKind::Http => "http",
        ProxyKind::Socks5 => "socks5h",
        ProxyKind::Direct | ProxyKind::System => unreachable!("handled by caller"),
    };

    // 裸 IPv6 地址（含冒号且未加方括号）需补齐 `[...]` 才能拼成合法代理 URL。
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
