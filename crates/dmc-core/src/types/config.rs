//! 全局应用配置与内存脱敏凭据类型（Global `config.toml` & redacted secret types）。
//!
//! 定义 `<AppDir>/config.toml` 中的镜像、网络代理/DoH、AI 模型档案与界面偏好结构，
//! 以及析构自动清零且永不打印明文的 `RedactedSecret`。

mod network;

pub use network::{MirrorEntry, MirrorSettings, NetworkSettings, ProxyKind};

use std::fmt;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use super::auth::AccountRecord;
pub use super::validate_update_feed_url;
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
    1_048_576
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
    /// 可选的自定义微软 OAuth 公开客户端 ID（覆盖默认构建或环境变量注入值，不含密钥）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms_client_id: Option<String>,
    /// 可选的自定义启动器更新源 JSON 地址（仅允许 HTTPS 或本机回环地址，不含账密）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_feed_url: Option<String>,
    /// 全局默认 JVM 最大堆内存（MiB）；`0` 表示按本机物理内存自动匹配。
    #[serde(default)]
    pub default_memory_mb: u32,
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
            ms_client_id: None,
            update_feed_url: None,
            default_memory_mb: 0,
            ai_enabled: true,
            ai_profiles: Vec::new(),
            ui: UiSettings::default(),
        }
    }
}

impl AppConfig {
    /// 当前支持的最高 `config.toml` 配置结构版本号。
    pub const CURRENT_SCHEMA_VERSION: u32 = 1;

    /// 校验 `schema_version`、网络边界/代理红线、全局内存与全部账号凭据引用键的合法性。
    pub fn validate(&self) -> DmcResult<()> {
        if self.schema_version == 0 || self.schema_version > Self::CURRENT_SCHEMA_VERSION {
            return Err(DmcError::invalid_params(format!(
                "Unsupported config.toml schema_version {} (supported: 1..={})",
                self.schema_version,
                Self::CURRENT_SCHEMA_VERSION,
            )));
        }
        if self.default_memory_mb != 0 && !(512..=65536).contains(&self.default_memory_mb) {
            return Err(DmcError::invalid_params(
                "default_memory_mb must be 0 (auto) or between 512 and 65536 MiB",
            ));
        }
        if let Some(id) = self.ms_client_id.as_deref() {
            let trimmed = id.trim();
            if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err(DmcError::invalid_params("微软登录 Client ID 无效。"));
            }
        }
        if let Some(feed) = self
            .update_feed_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_update_feed_url(feed)?;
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
        for opt in [
            &mut self.network.proxy_cred_key,
            &mut self.ms_client_id,
            &mut self.update_feed_url,
        ] {
            if let Some(val) = opt {
                let trimmed = val.trim().to_owned();
                if trimmed.is_empty() {
                    *opt = None;
                } else {
                    *val = trimmed;
                }
            }
        }
        for account in &mut self.accounts {
            if let Some(key) = &mut account.cred_key {
                *key = key.trim().to_owned();
            }
        }
    }
}
