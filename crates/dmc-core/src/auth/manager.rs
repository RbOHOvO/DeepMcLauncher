//! Resolves the effective account and dispatches launch authentication.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::OfflineAuthProvider;
use crate::error::{DmcError, DmcResult};
use crate::traits::AuthProvider;
use crate::types::{AccountKind, AccountRecord, InstanceAccountSpec, LaunchAuthTokens};

/// Account records and the default selection come from the application's configuration.
pub struct AuthManager {
    offline: OfflineAuthProvider,
    microsoft: Arc<dyn AuthProvider>,
    yggdrasil: Arc<dyn AuthProvider>,
}

impl AuthManager {
    pub fn new(
        microsoft: Arc<dyn AuthProvider>,
        yggdrasil: Arc<dyn AuthProvider>,
    ) -> DmcResult<Self> {
        if microsoft.kind() != AccountKind::Microsoft || yggdrasil.kind() != AccountKind::Yggdrasil
        {
            return Err(DmcError::invalid_params("登录提供者类型配置不正确。"));
        }
        Ok(Self {
            offline: OfflineAuthProvider,
            microsoft,
            yggdrasil,
        })
    }

    pub fn resolve_account<'a>(
        instance: &InstanceAccountSpec,
        default_account_id: Option<&str>,
        accounts: &'a [AccountRecord],
    ) -> DmcResult<&'a AccountRecord> {
        let override_id = instance.override_account_id.trim();
        let account_id = if override_id.is_empty() {
            default_account_id
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| DmcError::auth_failed("请为此版本选择账号，或设置全局默认账号。"))?
        } else {
            override_id
        };
        accounts
            .iter()
            .find(|account| account.id == account_id)
            .ok_or_else(|| DmcError::auth_failed("选中的账号已不存在，请重新选择账号。"))
    }

    pub fn provider(&self, kind: AccountKind) -> &dyn AuthProvider {
        match kind {
            AccountKind::Offline => &self.offline,
            AccountKind::Microsoft => self.microsoft.as_ref(),
            AccountKind::Yggdrasil => self.yggdrasil.as_ref(),
        }
    }

    pub async fn refresh_or_prepare_launch(
        &self,
        instance: &InstanceAccountSpec,
        default_account_id: Option<&str>,
        accounts: &[AccountRecord],
        cancel: CancellationToken,
    ) -> DmcResult<LaunchAuthTokens> {
        let account = Self::resolve_account(instance, default_account_id, accounts)?;
        self.provider(account.kind)
            .refresh_or_prepare_launch(account, cancel)
            .await
    }
}
