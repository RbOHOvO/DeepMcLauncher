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
