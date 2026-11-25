//! Account registration, canonical `cred_key` synchronization, and zero-clone launch auth resolution.
//! 账号与登录编排：统一规范化 `cred_key` 入库、串行提交配置，并在读锁内零整表拷贝解析启动令牌。

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::auth::offline::OfflineAppearance;
use crate::auth::{
    normalize_account_cred_key, AuthCredentialStore, AuthCredentials, AuthManager,
    OfflineAuthProvider,
};
use crate::error::{DmcError, DmcResult};
use crate::types::{AccountRecord, InstanceAccountSpec, InstanceConfig, LaunchAuthTokens};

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

    /// Canonicalizes `account.cred_key` (A18) and inserts or updates `account` in `config.toml`
    /// through the serialized configuration commit pipeline.
    pub async fn upsert_account(
        &self,
        mut account: AccountRecord,
        set_as_default: bool,
    ) -> DmcResult<()> {
        normalize_account_cred_key(&mut account)?;
        self.commit_config_mutation(
            move |next| {
                if let Some(existing) = next.accounts.iter_mut().find(|a| a.id == account.id) {
                    *existing = account.clone();
                } else {
                    next.accounts.push(account.clone());
                }
                if set_as_default || next.default_account_id.is_none() {
                    next.default_account_id = Some(account.id);
                }
                Ok(())
            },
            None,
        )
        .await
    }

    /// Canonicalizes `account.cred_key` in-place so `credentials.enc` and `config.toml` always
    /// store the exact same trimmed key (A18), encrypting all tokens atomically.
    pub async fn save_account_with_credentials(
        &self,
        mut account: AccountRecord,
        credentials: &AuthCredentials,
        set_as_default: bool,
    ) -> DmcResult<()> {
        let p = self.persistent()?;
        let cred_key = normalize_account_cred_key(&mut account)?.ok_or_else(|| {
            DmcError::invalid_params("AccountRecord must define cred_key to store credentials")
        })?;
        p.auth_store.save(&cred_key, credentials).await?;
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
        self.prepare_launch_auth_for_instance(&instance, account_id_override, cancel)
            .await
    }

    /// Internal launch helper reusing an already-loaded [`InstanceConfig`] snapshot (A6) and
    /// cloning ONLY the single resolved [`AccountRecord`] under `config.read()` (C2).
    pub(super) async fn prepare_launch_auth_for_instance(
        &self,
        instance: &InstanceConfig,
        account_id_override: Option<&str>,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchAuthTokens> {
        let p = self.persistent()?;
        let effective_spec = match account_id_override
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            Some(override_id) => InstanceAccountSpec {
                override_account_id: override_id.to_string(),
            },
            None => instance.account.clone(),
        };

        let selected_account = {
            let cfg = self.config.read().await;
            AuthManager::resolve_account(
                &effective_spec,
                cfg.default_account_id.as_deref(),
                &cfg.accounts,
            )?
            .clone()
        };

        let tokens = p
            .auth_manager
            .provider(selected_account.kind)
            .refresh_or_prepare_launch(&selected_account, cancel)
            .await?;

        if !tokens.access_token.is_empty() && tokens.access_token != "0" {
            self.redactor.register("mc_token", &tokens.access_token);
        }
        Ok(tokens)
    }
}
