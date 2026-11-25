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

/// 内存敏感字符串封装：析构时自动覆写清零（`ZeroizeOnDrop`），`Debug` / `Display` 永不打印明文。
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    /// 封装明文敏感字符串（令牌、密码或 API Key）。
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// 显式读取内部明文（仅限加密落盘、请求鉴权或脱敏词典注册等受控边界调用）。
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

/// 按模型/供应商配置的思考链回放策略（供 M3 `dmc-ai` 防止 DeepSeek 思考模式报 HTTP 400）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningReplayPolicy {
    #[default]
    Auto,
    PreserveAcrossTurnsWithTools,
    CurrentUserTurnOnly,
    Omit,
}

/// 持久化在 `config.toml` 中的 AI 模型非敏感元数据（API Key 仅存于 `credentials.enc`）。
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

/// 持久化在 `config.toml` 中的桌面视觉与交互偏好（主题、信号色、颜文字与微动效）。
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

/// 全局应用总配置，持久化于 `<AppDir>/config.toml`。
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
    /// 当前支持的最高 `config.toml` 配置结构版本号。
    pub const CURRENT_SCHEMA_VERSION: u32 = 1;

    /// 校验 `schema_version`、网络边界/代理红线与全部账号凭据引用键的合法性。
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

    /// 原地裁剪 `proxy_cred_key` 与各账号 `cred_key` 首尾空白，保证配置与凭据箱键名严格对齐。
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
