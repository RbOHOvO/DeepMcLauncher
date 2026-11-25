//! Account registration, encrypted credential synchronization, and launch auth resolution on `AppCore`.
//! 账号与登录编排：负责离线/微软/外置账号登记、加密凭据入箱与脱敏注册，以及启动前令牌准备。

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::auth::offline::OfflineAppearance;
use crate::auth::{AuthCredentialStore, AuthCredentials, OfflineAuthProvider};
use crate::error::{DmcError, DmcResult};
use crate::types::{AccountRecord, InstanceAccountSpec, LaunchAuthTokens};

use super::AppCore;

impl AppCore {
    /// Creates an offline account and persists it into `config.toml`.
    pub async fn add_offline_account(
        &self,
        username: impl Into<String>,
        custom_uuid: Option<Uuid>,
        set_as_default: bool,
    ) -> DmcResult<AccountRecord> {
        let created = OfflineAuthProvider.create_account(
            username,
            custom_uuid,
            OfflineAppearance::default(),
        )?;
        self.upsert_account(created.account.clone(), set_as_default)
            .await?;
        Ok(created.account)
    }

    /// Inserts or updates an `AccountRecord` in `config.toml`.
    pub async fn upsert_account(
        &self,
        account: AccountRecord,
        set_as_default: bool,
    ) -> DmcResult<()> {
        let mut guard = self.config.write().await;
        let mut next = guard.clone();
        if let Some(existing) = next.accounts.iter_mut().find(|a| a.id == account.id) {
            *existing = account.clone();
        } else {
            next.accounts.push(account.clone());
        }
        if set_as_default || next.default_account_id.is_none() {
            next.default_account_id = Some(account.id);
        }
        if let Some(p) = &self.persistent {
            p.config_store.save(&next)?;
        }
        *guard = next;
        Ok(())
    }

    /// Encrypts `credentials` into `credentials.enc` (registering all tokens with `Redactor`)
    /// and persists the accompanying non-secret `AccountRecord` into `config.toml`.
    pub async fn save_account_with_credentials(
        &self,
        account: AccountRecord,
        credentials: &AuthCredentials,
        set_as_default: bool,
    ) -> DmcResult<()> {
        let p = self.persistent()?;
        let cred_key = account
            .cred_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .ok_or_else(|| {
                DmcError::invalid_params("AccountRecord must define cred_key to store credentials")
            })?;
        p.auth_store.save(cred_key, credentials).await?;
        self.upsert_account(account, set_as_default).await
    }

    /// Resolves the instance's effective account (instance override or global default)
    /// and prepares ephemeral `LaunchAuthTokens`, registering the access token with `Redactor`.
    pub async fn prepare_launch_auth(
        &self,
        instance_id: &str,
        account_id_override: Option<&str>,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchAuthTokens> {
        let p = self.persistent()?;
        let instance = p.instance_store.load_instance(instance_id)?;
        let effective_spec = match account_id_override
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            Some(override_id) => InstanceAccountSpec {
                override_account_id: override_id.to_string(),
            },
            None => instance.account,
        };
        let (default_account_id, accounts) = {
            let cfg = self.config.read().await;
            (cfg.default_account_id.clone(), cfg.accounts.clone())
        };
        let tokens = p
            .auth_manager
            .refresh_or_prepare_launch(
                &effective_spec,
                default_account_id.as_deref(),
                &accounts,
                cancel,
            )
            .await?;
        if !tokens.access_token.is_empty() && tokens.access_token != "0" {
            self.redactor.register("mc_token", &tokens.access_token);
        }
        Ok(tokens)
    }
}
