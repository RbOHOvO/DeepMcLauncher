//! 账号登记、规范化 `cred_key` 同步与启动认证编排。
//!
//! 统一通过串行配置提交管道更新 `config.toml` 账号元数据，将敏感令牌加密写入 `credentials.enc`，
//! 并在读锁内仅克隆单条命中账号以解析临时启动令牌。

use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::auth::offline::OfflineAppearance;
use crate::auth::{
    normalize_account_cred_key, normalize_cred_key, AuthCredentialStore, AuthCredentials,
    AuthManager, MicrosoftAuthProvider, MicrosoftEndpoints, OfflineAuthProvider,
};
use crate::error::{DmcError, DmcResult};
use crate::security::VaultOp;
use crate::types::{
    AccountRecord, InstanceAccountSpec, InstanceConfig, LaunchAuthTokens, RedactedSecret,
};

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

    /// 从 `config.toml` 原子移除指定账号并自动维护 `default_account_id`，随后清理 `credentials.enc` 中不再被引用的凭据。
    pub async fn remove_account(&self, account_id: &str) -> DmcResult<AccountRecord> {
        let target_id = account_id.trim();
        if target_id.is_empty() {
            return Err(DmcError::invalid_params("账号 ID 不能为空。"));
        }
        let mut removed_slot: Option<(AccountRecord, Option<String>)> = None;
        self.commit_config_mutation(
            |next| {
                let idx = next
                    .accounts
                    .iter()
                    .position(|a| a.id == target_id)
                    .ok_or_else(|| DmcError::not_found("指定账号不存在。"))?;
                let removed = next.accounts.remove(idx);
                if next.default_account_id.as_deref() == Some(removed.id.as_str()) {
                    next.default_account_id = next.accounts.first().map(|a| a.id.clone());
                }
                let orphan = normalized_key(removed.cred_key.as_deref())
                    .filter(|k| {
                        !next
                            .accounts
                            .iter()
                            .any(|a| normalized_key(a.cred_key.as_deref()) == Some(*k))
                    })
                    .map(str::to_owned);
                removed_slot = Some((removed, orphan));
                Ok(())
            },
            None,
        )
        .await?;

        let (removed, orphan_key) =
            removed_slot.ok_or_else(|| DmcError::internal("账号移除状态未提交。"))?;
        if let (Some(p), Some(cred_key)) = (&self.persistent, orphan_key) {
            p.auth_store.remove(&cred_key).await?;
        }
        Ok(removed)
    }

    /// 将代理账密原子加密写入 `credentials.enc` 并注册到 `Redactor`；若当前配置正在使用该 `cred_key` 则自动热重载代理客户端。
    pub async fn save_proxy_credentials(
        &self,
        cred_key: &str,
        username: &str,
        password: RedactedSecret,
    ) -> DmcResult<String> {
        let user = username.trim();
        if user.is_empty() || password.expose_secret().is_empty() {
            return Err(DmcError::invalid_params("代理用户名与密码不能为空。"));
        }
        if password.expose_secret() != "0" {
            self.redactor
                .register("proxy_auth", password.expose_secret());
        }
        let key = normalize_cred_key(cred_key)?.to_owned();
        let user_op = VaultOp::set_tagged(
            format!("{key}:username"),
            RedactedSecret::new(user.to_owned()),
            "proxy_user",
        );
        let pass_op = VaultOp::set_tagged(format!("{key}:password"), password, "proxy_auth");
        self.persistent()?
            .vault
            .update_batch_async(vec![user_op, pass_op, VaultOp::remove(key.clone())])
            .await?;

        if self
            .config
            .read()
            .await
            .network
            .proxy_cred_key
            .as_deref()
            .map(str::trim)
            == Some(key.as_str())
        {
            self.commit_config_mutation(|_| Ok(()), None).await?;
        }
        Ok(key)
    }

    /// 获取绑定当前网络/代理状态的微软鉴权提供方；若传入显式 `client_id` 则派生使用该 ID 的提供方实例。
    pub fn microsoft_provider(&self, client_id: Option<&str>) -> DmcResult<MicrosoftAuthProvider> {
        let p = self.persistent()?;
        if let Some(custom_id) = client_id.map(str::trim).filter(|s| !s.is_empty()) {
            let factory = super::build_auth_client_factory(Arc::clone(&p.live_auth_network));
            let store: Arc<dyn AuthCredentialStore> =
                Arc::clone(&p.auth_store) as Arc<dyn AuthCredentialStore>;
            MicrosoftAuthProvider::with_client_factory(
                Some(custom_id),
                MicrosoftEndpoints::default(),
                factory,
                store,
            )
        } else {
            Ok((*p.microsoft_auth).clone())
        }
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

fn normalized_key(raw: Option<&str>) -> Option<&str> {
    raw.and_then(|s| normalize_cred_key(s).ok())
}
