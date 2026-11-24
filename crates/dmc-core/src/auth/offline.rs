//! Offline account creation and the UUID algorithm used by the Minecraft server.

use std::path::PathBuf;

use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{account_uuid, check_account_kind};
use crate::error::{DmcError, DmcResult};
use crate::traits::AuthProvider;
use crate::types::{AccountKind, AccountRecord, LaunchAuthTokens};

mod md5;

/// Local files associated with an offline account. Persist this alongside the record
/// to retain the cape path, which has no field in the shared account schema.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfflineAppearance {
    pub skin_path: Option<PathBuf>,
    pub cape_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineAccount {
    pub account: AccountRecord,
    pub appearance: OfflineAppearance,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OfflineAuthProvider;

impl OfflineAuthProvider {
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
                yggdrasil_api_url: None,
                cred_key: None,
                skin_url,
                updated_at: Utc::now().to_rfc3339(),
            },
            appearance,
        })
    }
}

/// Equivalent to Java's `UUID.nameUUIDFromBytes` with the UTF-8 Minecraft offline prefix.
pub fn offline_uuid(username: &str) -> Uuid {
    let bytes = format!("OfflinePlayer:{username}");
    uuid::Builder::from_md5_bytes(md5::digest(bytes.as_bytes())).into_uuid()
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
            extra_jvm_args: Vec::new(),
        })
    }
}
