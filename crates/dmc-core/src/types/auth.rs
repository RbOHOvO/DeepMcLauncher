//! 账号元数据与启动期脱敏令牌类型（Account metadata & ephemeral launch tokens）。
//!
//! 账号非敏感元数据落盘在 `config.toml`，真实令牌存于 `credentials.enc`；
//! `LaunchAuthTokens` 仅在拉起 JVM 瞬间驻留内存，析构自动清零且 `Debug` 强制脱敏。

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// 支持的 Minecraft 账号认证方式（离线 / 微软正版 / 外置皮肤站）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AccountKind {
    /// 使用本地角色离线启动。
    Offline,
    /// 使用微软正版账号登录。
    Microsoft,
    /// 使用外置皮肤站登录。
    Yggdrasil,
}

/// 持久化在 `config.toml` 中的账号非敏感元数据（真实令牌严禁落盘于此，仅存于 `credentials.enc`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountRecord {
    /// 配置中用于引用该账号的唯一标识。
    pub id: String,
    /// 账号所使用的认证渠道。
    pub kind: AccountKind,
    /// Minecraft 角色显示名称。
    pub username: String,
    /// Minecraft 角色 UUID。
    pub uuid: String,
    /// 外置皮肤站 API 根地址。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yggdrasil_api_url: Option<String>,
    /// 加密凭据仓库中的引用键。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cred_key: Option<String>,
    /// 用于界面展示的可选皮肤地址。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin_url: Option<String>,
    /// 最初登录时使用的公开微软 OAuth 客户端 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms_client_id: Option<String>,
    /// 最后一次更新账号元数据的 RFC 3339 时间。
    pub updated_at: String,
}

/// 仅在启动 JVM 瞬间驻留内存的临时认证凭据（析构自动清零，`Debug` 严格脱敏 `access_token`）。
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct LaunchAuthTokens {
    /// Minecraft 角色显示名称。
    pub username: String,
    /// Minecraft 角色 UUID。
    pub uuid: String,
    /// 传给游戏进程的临时访问令牌。
    pub access_token: String,
    /// 传给游戏进程的账号类型。
    pub user_type: String,
    /// 可选 Xbox User ID（微软正版填入 `${auth_xuid}`）。
    pub xuid: Option<String>,
    /// 可选应用客户端标识（微软正版填入 `${clientid}`）。
    pub client_id: Option<String>,
    /// 认证提供方要求附加的 JVM 参数。
    pub extra_jvm_args: Vec<String>,
}

impl fmt::Debug for LaunchAuthTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchAuthTokens")
            .field("username", &self.username)
            .field("uuid", &self.uuid)
            .field("access_token", &"<REDACTED:mc_token>")
            .field("user_type", &self.user_type)
            .field("has_xuid", &self.xuid.is_some())
            .field("has_client_id", &self.client_id.is_some())
            .field("extra_jvm_args_count", &self.extra_jvm_args.len())
            .finish()
    }
}
