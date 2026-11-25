//! 账号元数据与启动期脱敏令牌类型（Account metadata & ephemeral launch tokens）。
//!
//! 账号非敏感元数据落盘在 `config.toml`，真实令牌存于 `credentials.enc`；
//! `LaunchAuthTokens` 仅在拉起 JVM 瞬间驻留内存，析构自动清零且 `Debug` 强制脱敏。

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Supported Minecraft account authentication kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AccountKind {
    Offline,
    Microsoft,
    Yggdrasil,
}

/// Account metadata persisted in `config.toml` (secrets live exclusively in `credentials.enc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountRecord {
    pub id: String,
    pub kind: AccountKind,
    pub username: String,
    pub uuid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yggdrasil_api_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cred_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin_url: Option<String>,
    pub updated_at: String,
}

/// Ephemeral launch authentication tokens kept in memory only for JVM startup.
/// Zeroized on drop; `Debug` strictly redacts `access_token`.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct LaunchAuthTokens {
    pub username: String,
    pub uuid: String,
    pub access_token: String,
    pub user_type: String,
    pub extra_jvm_args: Vec<String>,
}

impl fmt::Debug for LaunchAuthTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchAuthTokens")
            .field("username", &self.username)
            .field("uuid", &self.uuid)
            .field("access_token", &"<REDACTED:mc_token>")
            .field("user_type", &self.user_type)
            .field("extra_jvm_args_count", &self.extra_jvm_args.len())
            .finish()
    }
}
