//! 全局应用配置与内存脱敏凭据类型（Global `config.toml` & redacted secret types）。
//!
//! 定义 `<AppDir>/config.toml` 中的镜像、网络代理/DoH、AI 模型档案与界面偏好结构，
//! 以及析构自动清零且永不打印明文的 `RedactedSecret`。

use std::fmt;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use super::auth::AccountRecord;
use crate::error::{DmcError, DmcResult};

/// Wrapper for in-memory secret strings that zeroizes on drop and never prints plaintext.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<REDACTED:secret>")
    }
}

impl fmt::Display for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<REDACTED:secret>")
    }
}

/// Single download mirror entry in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MirrorEntry {
    pub enabled: bool,
    pub priority: i32,
}

/// Download mirror configuration (Mojang official + BMCLAPI).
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

/// Network proxy mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProxyKind {
    #[default]
    Direct,
    System,
    Http,
    Socks5,
}

/// Network and download transport settings stored in `config.toml`.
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
    /// Reference key in `credentials.enc` for proxy username/password; never store plaintext here.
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
    pub const MIN_CONCURRENCY: usize = 1;
    pub const MAX_CONCURRENCY: usize = 128;

    /// Validates concurrency bounds (`1..=128`) and rejects plaintext proxy/DoH userinfo credentials.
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
            let trimmed = host.trim();
            if trimmed.contains('@')
                || trimmed.contains("://")
                || trimmed.contains('/')
                || trimmed.contains('\\')
                || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(DmcError::invalid_params(
                    "network.proxy_host must be a bare hostname or IP without scheme, path, whitespace, or plaintext userinfo credentials",
                ));
            }
        }

        if matches!(self.proxy_kind, ProxyKind::Http | ProxyKind::Socks5) {
            let has_host = self
                .proxy_host
                .as_deref()
                .map(str::trim)
                .is_some_and(|h| !h.is_empty());
            let has_port = self.proxy_port.is_some_and(|p| p > 0);
            if !has_host || !has_port {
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

/// Per-model reasoning replay strategy metadata (used by `dmc-ai` in M3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningReplayPolicy {
    #[default]
    Auto,
    PreserveAcrossTurnsWithTools,
    CurrentUserTurnOnly,
    Omit,
}

/// Non-secret AI model profile metadata stored in `config.toml` (API key stored in `credentials.enc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AiProfileMeta {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub model_id: String,
    pub cred_key: String,
    #[serde(default = "default_ai_role")]
    pub role: String,
    #[serde(default = "default_context_window")]
    pub context_window: u32,
    #[serde(default)]
    pub reasoning_replay_policy: ReasoningReplayPolicy,
    #[serde(default)]
    pub is_active: bool,
}

fn default_ai_role() -> String {
    "primary".to_string()
}

const fn default_context_window() -> u32 {
    65_536
}

/// UI preferences persisted in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiSettings {
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_accent")]
    pub accent: String,
    #[serde(default = "super::default_true")]
    pub fun_kaomoji: bool,
    #[serde(default = "super::default_true")]
    pub paper_grain: bool,
    #[serde(default)]
    pub reduce_motion: bool,
}

fn default_theme() -> String {
    "light".to_string()
}

fn default_accent() -> String {
    "cobalt".to_string()
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: default_theme(),
            accent: default_accent(),
            fun_kaomoji: true,
            paper_grain: true,
            reduce_motion: false,
        }
    }
}

/// Global application configuration persisted in `<AppDir>/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppConfig {
    #[serde(default = "super::default_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_root: Option<PathBuf>,
    #[serde(default)]
    pub mirrors: MirrorSettings,
    #[serde(default)]
    pub network: NetworkSettings,
    #[serde(default)]
    pub accounts: Vec<AccountRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_account_id: Option<String>,
    #[serde(default = "super::default_true")]
    pub ai_enabled: bool,
    #[serde(default)]
    pub ai_profiles: Vec<AiProfileMeta>,
    #[serde(default)]
    pub ui: UiSettings,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: super::default_schema_version(),
            data_root: None,
            mirrors: MirrorSettings::default(),
            network: NetworkSettings::default(),
            accounts: Vec::new(),
            default_account_id: None,
            ai_enabled: true,
            ai_profiles: Vec::new(),
            ui: UiSettings::default(),
        }
    }
}

impl AppConfig {
    pub const CURRENT_SCHEMA_VERSION: u32 = 1;

    /// Validates `schema_version`, `network` bounds/proxy invariants, and account credential keys.
    pub fn validate(&self) -> DmcResult<()> {
        if self.schema_version == 0 || self.schema_version > Self::CURRENT_SCHEMA_VERSION {
            return Err(DmcError::invalid_params(format!(
                "Unsupported config.toml schema_version {} (supported: 1..={})",
                self.schema_version,
                Self::CURRENT_SCHEMA_VERSION,
            )));
        }
        self.network.validate()?;
        if self
            .accounts
            .iter()
            .filter_map(|account| account.cred_key.as_deref())
            .any(|key| key.trim().is_empty() || key.chars().any(char::is_control))
        {
            return Err(DmcError::invalid_params(
                "Account cred_key must not be blank or contain control characters",
            ));
        }
        Ok(())
    }

    /// Canonicalizes whitespace-sensitive reference keys (`cred_key`, `proxy_cred_key`) in place.
    pub fn normalize(&mut self) {
        if let Some(key) = &mut self.network.proxy_cred_key {
            let trimmed = key.trim().to_owned();
            if trimmed.is_empty() {
                self.network.proxy_cred_key = None;
            } else {
                *key = trimmed;
            }
        }
        for account in &mut self.accounts {
            if let Some(key) = &mut account.cred_key {
                *key = key.trim().to_owned();
            }
        }
    }
}
