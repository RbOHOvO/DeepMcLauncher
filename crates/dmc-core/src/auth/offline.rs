//! 离线模式账号创建与兼容原版服务端 `OfflinePlayer:<name>` 的确定性 UUID 生成。
//!
//! 完全零网络依赖、零 AI/微软配置要求（`INV-01`）：使用与 Java 标准库 `UUID.nameUUIDFromBytes` 完全一致的
//! MD5 v3 算法由玩家名派生固定 UUID，确保局域网联机与离线服中的背包存档始终绑定同一角色。

use std::path::PathBuf;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{account_uuid, check_account_kind};
use crate::error::{DmcError, DmcResult};
use crate::traits::AuthProvider;
use crate::types::{AccountKind, AccountRecord, LaunchAuthTokens};

mod md5;

/// 离线账号可选绑定的本地皮肤与披风纹理路径。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfflineAppearance {
    /// 本地自定义皮肤 PNG 文件路径。
    pub skin_path: Option<PathBuf>,
    /// 本地自定义披风 PNG 文件路径。
    pub cape_path: Option<PathBuf>,
}

/// 创建完成的离线账号记录及其本地外观附加信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineAccount {
    /// 可直接写入 `config.toml` 的通用账号记录。
    pub account: AccountRecord,
    /// 关联的本地皮肤/披风路径。
    pub appearance: OfflineAppearance,
}

/// 零网络依赖的离线账号鉴权提供者。
#[derive(Debug, Clone, Copy, Default)]
pub struct OfflineAuthProvider;

impl OfflineAuthProvider {
    /// 校验离线玩家名并创建 `OfflineAccount`（未指定 `custom_uuid` 时自动按原版离线规则派生确定性 UUID）。
    pub fn create_account(
        &self,
        username: impl Into<String>,
        custom_uuid: Option<Uuid>,
        appearance: OfflineAppearance,
    ) -> DmcResult<OfflineAccount> {
        let username = username.into();
        validate_name(&username)?;
        let uuid = custom_uuid.unwrap_or_else(|| offline_uuid(&username));
        let skin_url = appearance.skin_path.as_ref().and_then(|path| {
            url::Url::from_file_path(path)
                .ok()
                .map(String::from)
                .or_else(|| path.to_str().map(str::to_owned))
        });

        Ok(OfflineAccount {
            account: AccountRecord {
                id: Uuid::new_v4().to_string(),
                kind: AccountKind::Offline,
                username,
                uuid: uuid.simple().to_string(),
                ms_client_id: None,
                yggdrasil_api_url: None,
                cred_key: None,
                skin_url,
                updated_at: Utc::now().to_rfc3339(),
            },
            appearance,
        })
    }
}

/// 按 Minecraft 原版服务端算法计算 `"OfflinePlayer:<username>"` 的 UUID v3（等价于 Java `UUID.nameUUIDFromBytes`）。
pub fn offline_uuid(username: &str) -> Uuid {
    let bytes = format!("OfflinePlayer:{username}");
    uuid::Builder::from_md5_bytes(md5::digest(bytes.as_bytes())).into_uuid()
}

/// 离线账号自定义皮肤 PNG 原始字节上限（128 KiB）。
pub const MAX_OFFLINE_SKIN_BYTES: usize = 128 * 1024;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// 校验离线账号自定义皮肤 Data URL（须为 `data:image/png;base64,...`，解码后 `<= 131_072` 字节且含 PNG 文件头）。
pub fn validate_offline_skin_data_url(raw: &str) -> DmcResult<String> {
    let trimmed = raw.trim();
    let payload = trimmed
        .strip_prefix("data:image/png;base64,")
        .ok_or_else(|| {
            DmcError::invalid_params("离线皮肤必须为 data:image/png;base64,... 格式。")
        })?;
    let max_b64_len = MAX_OFFLINE_SKIN_BYTES.div_ceil(3) * 4;
    if payload.is_empty()
        || payload.len() > max_b64_len
        || payload.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(DmcError::invalid_params(
            "离线皮肤 PNG 体积超过 128 KiB 上限或 Base64 格式无效。",
        ));
    }
    let decoded = BASE64_STANDARD
        .decode(payload)
        .map_err(|_| DmcError::invalid_params("离线皮肤 Base64 解码失败。"))?;
    if decoded.len() > MAX_OFFLINE_SKIN_BYTES || !decoded.starts_with(PNG_MAGIC) {
        return Err(DmcError::invalid_params(
            "离线皮肤必须是 128 KiB 以内的合法 PNG 图像。",
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_name(username: &str) -> DmcResult<()> {
    if username.trim().is_empty() || username.chars().any(char::is_control) {
        Err(DmcError::auth_failed("请输入有效的离线玩家名。"))
    } else {
        Ok(())
    }
}

#[async_trait]
impl AuthProvider for OfflineAuthProvider {
    fn kind(&self) -> AccountKind {
        AccountKind::Offline
    }

    async fn refresh_or_prepare_launch(
        &self,
        account: &AccountRecord,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchAuthTokens> {
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("登录已取消。"));
        }
        check_account_kind(account, self.kind())?;
        validate_name(&account.username)?;
        let uuid = if account.uuid.is_empty() {
            offline_uuid(&account.username)
        } else {
            account_uuid(&account.uuid)?
        };

        Ok(LaunchAuthTokens {
            username: account.username.clone(),
            uuid: uuid.simple().to_string(),
            access_token: "0".to_owned(),
            user_type: "legacy".to_owned(),
            xuid: None,
            client_id: None,
            extra_jvm_args: Vec::new(),
        })
    }
}
