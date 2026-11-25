//! 账号登记、规范化 `cred_key` 同步与启动认证编排。
//!
//! 统一通过串行配置提交管道更新 `config.toml` 账号元数据，将敏感令牌加密写入 `credentials.enc`，
//! 并在读锁内仅克隆单条命中账号以解析临时启动令牌。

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
    /// 创建离线账号（支持自定义 UUID）并持久化写入 `config.toml`。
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

    /// 规范化 `account.cred_key` 后通过串行提交管道新增或更新 `config.toml` 中的账号记录。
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

    /// 原地规范化 `account.cred_key`，先将敏感令牌原子加密写入 `credentials.enc`，
    /// 再持久化账号元数据到 `config.toml`，保证两端键名严格一致且绝不残留无凭据的脏记录。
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
        // 先落盘加密凭据再写 `config.toml`，避免配置已指向新账号但密文尚未写入的竞态。
        p.auth_store.save(&cred_key, credentials).await?;
        self.upsert_account(account, set_as_default).await
    }

    /// 解析指定实例的有效账号（实例专属覆写优先于全局默认号），刷新并准备临时启动令牌，
    /// 同时将真实访问令牌登记进全局脱敏网关 `Redactor`。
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

    /// 供启动流程复用的内部认证辅助：直接复用已加载的 [`InstanceConfig`] 快照，
    /// 并在 `config.read()` 短读锁内仅克隆命中的单个 [`AccountRecord`]，避免整表拷贝。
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

        // 跳过离线占位令牌 `"0"`，避免把普通数字 `0` 误注册进脱敏词典污染全部日志。
        if !tokens.access_token.is_empty() && tokens.access_token != "0" {
            self.redactor.register("mc_token", &tokens.access_token);
        }
        Ok(tokens)
    }
}
