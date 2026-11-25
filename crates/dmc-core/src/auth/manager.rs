//! 启动前账号决策与三类鉴权统一路由中心（`AuthManager`）。
//!
//! 负责按「实例独立绑定账号 `override_account_id` 优先 -> 全局默认账号 `default_account_id` 兜底」选出本次启动生效的账号，
//! 并自动分发给离线、微软或外置 Yggdrasil 提供者完成令牌验活/静默刷新，向启动器输出立即可用的 `LaunchAuthTokens`。

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::OfflineAuthProvider;
use crate::error::{DmcError, DmcResult};
use crate::traits::AuthProvider;
use crate::types::{AccountKind, AccountRecord, InstanceAccountSpec, LaunchAuthTokens};

/// 统一管理离线、微软正版与外置 Yggdrasil 三类登录提供者的路由门面。
pub struct AuthManager {
    offline: OfflineAuthProvider,
    microsoft: Arc<dyn AuthProvider>,
    yggdrasil: Arc<dyn AuthProvider>,
}

impl AuthManager {
    /// 组装 `AuthManager`，并在构造期强校验传入的微软与外置提供者 `kind()` 未被错配。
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

    /// 解析某个实例启动时实际生效的账号记录（实例覆盖账号非空则优先使用，否则回退全局默认账号）。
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

    /// 根据账号类型 `AccountKind` 获取对应的 `AuthProvider` 实现引用。
    pub fn provider(&self, kind: AccountKind) -> &dyn AuthProvider {
        match kind {
            AccountKind::Offline => &self.offline,
            AccountKind::Microsoft => self.microsoft.as_ref(),
            AccountKind::Yggdrasil => self.yggdrasil.as_ref(),
        }
    }

    /// 解析目标账号并执行启动前令牌准备（有效则直返，过期则自动静默刷新并回写加密凭据库）。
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
