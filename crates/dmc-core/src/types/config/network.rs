//! Mirror selection and validated network settings persisted in the global configuration.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{DmcError, DmcResult};

/// `config.toml` 中单个下载镜像源的开关与优先级配置项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MirrorEntry {
    pub enabled: bool,
    pub priority: i32,
}

/// 下载镜像源总配置（支持 Mojang 官方源与 BMCLAPI 国内镜像热切换）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MirrorSettings {
    pub bmclapi: MirrorEntry,
    pub mojang: MirrorEntry,
    #[serde(default)]
    pub priority_order: Vec<String>,
}

impl Default for MirrorSettings {
    fn default() -> Self {
        Self {
            bmclapi: MirrorEntry {
                enabled: true,
                priority: 100,
            },
            mojang: MirrorEntry {
                enabled: true,
                priority: 10,
            },
            priority_order: vec!["bmclapi".to_string(), "mojang".to_string()],
        }
    }
}

/// 网络代理接入模式（直连 / 跟随系统 / HTTP / SOCKS5）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProxyKind {
    #[default]
    Direct,
    System,
    Http,
    Socks5,
}

/// 持久化在 `config.toml` 中的网络传输、DoH、代理与并发限速配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetworkSettings {
    #[serde(default)]
    pub doh_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doh_url: Option<String>,
    #[serde(default)]
    pub proxy_kind: ProxyKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_port: Option<u16>,
    /// 指向 `credentials.enc` 中代理账密的引用键名（严禁在此处存明文密码）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_cred_key: Option<String>,
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_limit_bytes_per_sec: Option<u64>,
    #[serde(default = "default_user_agent")]
    pub user_agent: String,
}

const fn default_max_concurrency() -> usize {
    16
}

fn default_user_agent() -> String {
    format!("DeepMinecraft/{}", env!("CARGO_PKG_VERSION"))
}

impl Default for NetworkSettings {
    fn default() -> Self {
        Self {
            doh_enabled: false,
            doh_url: None,
            proxy_kind: ProxyKind::Direct,
            proxy_host: None,
            proxy_port: None,
            proxy_cred_key: None,
            max_concurrency: default_max_concurrency(),
            speed_limit_bytes_per_sec: None,
            user_agent: default_user_agent(),
        }
    }
}

impl NetworkSettings {
    /// 允许配置的最小全局下载并发度。
    pub const MIN_CONCURRENCY: usize = 1;
    /// 允许配置的最大全局下载并发度（防止过多连接触发镜像限流或耗尽句柄）。
    pub const MAX_CONCURRENCY: usize = 128;

    /// 校验并发度边界（`1..=128`），并拒绝 `proxy_host` / `doh_url` 中夹带明文账密。
    pub fn validate(&self) -> DmcResult<()> {
        if !(Self::MIN_CONCURRENCY..=Self::MAX_CONCURRENCY).contains(&self.max_concurrency) {
            return Err(DmcError::invalid_params(format!(
                "network.max_concurrency must be within {}..={} (got {})",
                Self::MIN_CONCURRENCY,
                Self::MAX_CONCURRENCY,
                self.max_concurrency,
            )));
        }

        if let Some(host) = &self.proxy_host {
            let t = host.trim();
            if t.contains('@')
                || t.contains("://")
                || t.contains(['/', '\\'])
                || t.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(DmcError::invalid_params(
                    "network.proxy_host must be a bare hostname or IP without scheme, path, whitespace, or plaintext userinfo credentials",
                ));
            }
        }
        if matches!(self.proxy_kind, ProxyKind::Http | ProxyKind::Socks5) {
            let ok_host = self
                .proxy_host
                .as_deref()
                .map(str::trim)
                .is_some_and(|h| !h.is_empty());
            if !ok_host || !self.proxy_port.is_some_and(|p| p > 0) {
                return Err(DmcError::invalid_params(
                    "network.proxy_host and non-zero network.proxy_port are required when HTTP/SOCKS5 proxy is enabled",
                ));
            }
        }
        if let Some(raw_doh) = self
            .doh_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            let parsed = url::Url::parse(raw_doh)
                .map_err(|_| DmcError::invalid_params("Invalid network.doh_url"))?;
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(DmcError::invalid_params(
                    "network.doh_url must not contain plaintext userinfo credentials",
                ));
            }
        }

        Ok(())
    }
}
