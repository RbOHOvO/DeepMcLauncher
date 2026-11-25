//! 账号登记、规范化 `cred_key` 同步与启动认证编排。
//!
//! 统一通过串行配置提交管道更新 `config.toml` 账号元数据，将敏感令牌加密写入 `credentials.enc`，
//! 并在读锁内仅克隆单条命中账号以解析临时启动令牌。

use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::auth::offline::OfflineAppearance;
use crate::auth::{
    normalize_account_cred_key, normalize_cred_key, normalize_microsoft_client_id,
    normalize_proxy_cred_key, AuthCredentialStore, AuthCredentials, AuthManager,
    MicrosoftAuthProvider, MicrosoftEndpoints, OfflineAuthProvider,
};
use crate::error::{DmcError, DmcResult};
use crate::security::VaultOp;
use crate::traits::AuthProvider;
use crate::types::{
    AccountKind, AccountRecord, AppConfig, InstanceAccountSpec, InstanceConfig, LaunchAuthTokens,
    RedactedSecret,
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

    /// 规范化凭据键后串行更新账号记录；在线账号必须提供已登记的凭据键。
    pub async fn upsert_account(
        &self,
        mut account: AccountRecord,
        set_as_default: bool,
    ) -> DmcResult<()> {
        if account.kind != AccountKind::Offline && account.cred_key.is_none() {
            return Err(DmcError::invalid_params("在线账号缺少凭据，请重新登录。"));
        }
        let key = normalize_account_cred_key(&mut account)?;
        normalize_account_client_id(&mut account)?;
        let core = self.clone();
        tokio::spawn(async move {
            let _guard = core.lock_account_credential(key.as_deref()).await;
            if let (Some(p), Some(key)) = (&core.persistent, key.as_deref()) {
                if p.auth_store.load(key).await?.is_none() {
                    return Err(DmcError::not_found("账号凭据不存在，请重新登录。"));
                }
            }
            core.commit_config_mutation(
                |next| {
                    update_account(next, account, set_as_default);
                    Ok(())
                },
                None,
            )
            .await
            .map(drop)
        })
        .await
        .map_err(|err| DmcError::internal(format!("更新账号任务失败：{err}")))?
    }

    /// 原地规范化 `account.cred_key`，先将敏感令牌原子加密写入 `credentials.enc`，
    /// 再持久化账号元数据到 `config.toml`，保证两端键名严格一致且绝不残留无凭据的脏记录。
    pub async fn save_account_with_credentials(
        &self,
        mut account: AccountRecord,
        credentials: &AuthCredentials,
        set_as_default: bool,
    ) -> DmcResult<()> {
        self.persistent()?;
        let cred_key = normalize_account_cred_key(&mut account)?.ok_or_else(|| {
            DmcError::invalid_params("AccountRecord must define cred_key to store credentials")
        })?;
        normalize_account_client_id(&mut account)?;
        let core = self.clone();
        let credentials = credentials.clone();
        // 独立任务保证调用者在阻塞池落盘期间退出时，仍持锁完成提交或清理。
        tokio::spawn(async move {
            let _guard = core.cred_key_locks.lock(&cred_key).await;
            let p = core.persistent()?;
            let _commit_guard = core.config_commit_lock.lock().await;
            let mut candidate = core.config.read().await.clone();
            update_account(&mut candidate, account, set_as_default);
            candidate.validate()?;

            let previous = p.auth_store.snapshot(&cred_key).await?;
            let commit = async {
                p.auth_store.save(&cred_key, &credentials).await?;
                core.commit_config_candidate(candidate, None).await
            }
            .await;
            if let Err(err) = commit {
                return match p.auth_store.restore(&cred_key, previous).await {
                    Ok(()) => Err(err),
                    Err(cleanup) => {
                        Err(err.with_hint(format!("凭据回滚失败：{}", cleanup.message)))
                    }
                };
            }
            Ok(())
        })
        .await
        .map_err(|err| DmcError::internal(format!("保存登录账号任务失败：{err}")))?
    }

    /// 从配置中原子移除指定账号并维护默认账号，随后清理已无引用的加密凭据。
    pub async fn remove_account(&self, account_id: &str) -> DmcResult<AccountRecord> {
        let target_id = account_id.trim().to_owned();
        if target_id.is_empty() {
            return Err(DmcError::invalid_params("账号 ID 不能为空。"));
        }
        let core = self.clone();
        tokio::spawn(async move { core.remove_account_locked(&target_id).await })
            .await
            .map_err(|err| DmcError::internal(format!("移除登录账号任务失败：{err}")))?
    }

    async fn remove_account_locked(&self, target_id: &str) -> DmcResult<AccountRecord> {
        loop {
            let key = {
                let cfg = self.config.read().await;
                let account = cfg
                    .accounts
                    .iter()
                    .find(|a| a.id == target_id)
                    .ok_or_else(|| DmcError::not_found("指定账号不存在。"))?;
                normalized_key(account.cred_key.as_deref()).map(str::to_owned)
            };
            let _guard = self.lock_account_credential(key.as_deref()).await;
            let mut removed = None;
            let mut key_changed = false;
            let commit = self
                .commit_config_mutation(
                    |next| {
                        let idx = next
                            .accounts
                            .iter()
                            .position(|a| a.id == target_id)
                            .ok_or_else(|| DmcError::not_found("指定账号不存在。"))?;
                        if normalized_key(next.accounts[idx].cred_key.as_deref()) != key.as_deref()
                        {
                            key_changed = true;
                            return Err(DmcError::invalid_params("账号凭据键已变更。"));
                        }
                        let account = next.accounts.remove(idx);
                        if next.default_account_id.as_deref() == Some(account.id.as_str()) {
                            next.default_account_id = next.accounts.first().map(|a| a.id.clone());
                        }
                        removed = Some(account);
                        Ok(())
                    },
                    None,
                )
                .await;
            if key_changed {
                continue;
            }
            commit?;
            if let Some(key) = key {
                self.remove_unreferenced_credentials(&key).await?;
            }
            return removed.ok_or_else(|| DmcError::internal("账号移除状态未提交。"));
        }
    }

    async fn lock_account_credential(
        &self,
        key: Option<&str>,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        match key {
            Some(key) => Some(self.cred_key_locks.lock(key).await),
            None => None,
        }
    }

    async fn remove_unreferenced_credentials(&self, key: &str) -> DmcResult<()> {
        if let Some(p) = &self.persistent {
            let _commit_guard = self.config_commit_lock.lock().await;
            let referenced = self
                .config
                .read()
                .await
                .accounts
                .iter()
                .any(|a| normalized_key(a.cred_key.as_deref()) == Some(key));
            if !referenced {
                p.auth_store.remove(key).await?;
            }
        }
        Ok(())
    }

    /// 将代理账密原子加密写入 `credentials.enc` 并注册到 `Redactor`；若当前配置正在使用该 `cred_key` 则自动热重载代理客户端。
    pub async fn save_proxy_credentials(
        &self,
        cred_key: &str,
        username: &str,
        password: RedactedSecret,
    ) -> DmcResult<String> {
        let key = normalize_proxy_cred_key(cred_key)?.to_owned();
        let user = username.trim();
        if user.is_empty() || password.expose_secret().is_empty() {
            return Err(DmcError::invalid_params("代理用户名与密码不能为空。"));
        }
        if password.expose_secret() != "0" {
            self.redactor
                .register("proxy_auth", password.expose_secret());
        }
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
        if let Some(custom_id) = client_id.map(normalize_microsoft_client_id).transpose()? {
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

    fn microsoft_provider_for_account(
        &self,
        account: &AccountRecord,
    ) -> DmcResult<Option<MicrosoftAuthProvider>> {
        account
            .ms_client_id
            .as_deref()
            .filter(|_| account.kind == AccountKind::Microsoft)
            .map(|id| self.microsoft_provider(Some(id)))
            .transpose()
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
        self.persistent()?;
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

        let core = self.clone();
        let tokens = tokio::spawn(async move {
            let key = selected_account
                .cred_key
                .as_deref()
                .map(normalize_cred_key)
                .transpose()?;
            let _guard = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(DmcError::cancelled("登录已取消。")),
                guard = core.lock_account_credential(key) => guard,
            };
            let unchanged = core
                .config
                .read()
                .await
                .accounts
                .contains(&selected_account);
            if !unchanged {
                return Err(DmcError::not_found("选定账号已变更，请重新启动。"));
            }
            if let Some(provider) = core.microsoft_provider_for_account(&selected_account)? {
                provider
                    .refresh_or_prepare_launch(&selected_account, cancel)
                    .await
            } else {
                core.persistent()?
                    .auth_manager
                    .provider(selected_account.kind)
                    .refresh_or_prepare_launch(&selected_account, cancel)
                    .await
            }
        })
        .await
        .map_err(|err| DmcError::internal(format!("启动认证任务失败：{err}")))??;

        // 跳过离线占位令牌 `"0"`，避免把普通数字 `0` 误注册进脱敏词典污染全部日志。
        if !tokens.access_token.is_empty() && tokens.access_token != "0" {
            self.redactor.register("mc_token", &tokens.access_token);
        }
        Ok(tokens)
    }
}

fn normalize_account_client_id(account: &mut AccountRecord) -> DmcResult<()> {
    if let Some(id) = &mut account.ms_client_id {
        *id = normalize_microsoft_client_id(id)?.to_owned();
    }
    Ok(())
}

fn update_account(config: &mut AppConfig, account: AccountRecord, set_as_default: bool) {
    if set_as_default || config.default_account_id.is_none() {
        config.default_account_id = Some(account.id.clone());
    }
    if let Some(existing) = config.accounts.iter_mut().find(|a| a.id == account.id) {
        *existing = account;
    } else {
        config.accounts.push(account);
    }
}

fn normalized_key(raw: Option<&str>) -> Option<&str> {
    raw.and_then(|s| normalize_cred_key(s).ok())
}

#[cfg(test)]
#[path = "accounts_tests.rs"]
mod tests;
