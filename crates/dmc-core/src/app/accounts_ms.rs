//! 微软正版账号专用编排：同 UUID 原子去重保存、多级 Client ID 解析与配置状态探测。

use std::sync::Arc;

use crate::auth::{
    normalize_account_cred_key, normalize_cred_key, normalize_microsoft_client_id,
    AuthCredentialStore, AuthCredentials, MicrosoftAuthProvider, MicrosoftEndpoints,
};
use crate::error::{DmcError, DmcResult};
use crate::types::{AccountKind, AccountRecord};

use super::accounts::update_account;
use super::AppCore;

impl AppCore {
    /// 保存微软正版登录结果：在凭据锁与配置提交锁内原子核验同 UUID 微软账号并原地复用其 `id` 与 `cred_key`，
    /// 防止过期重登或并发登录产生重复条目与孤儿凭据，并返回归一化后的最终记录。
    pub async fn save_microsoft_login(
        &self,
        mut account: AccountRecord,
        credentials: &AuthCredentials,
        set_as_default: bool,
    ) -> DmcResult<AccountRecord> {
        self.persistent()?;
        let base_key = normalize_account_cred_key(&mut account)?.ok_or_else(|| {
            DmcError::invalid_params("AccountRecord must define cred_key to store credentials")
        })?;
        normalize_account_client_id(&mut account)?;
        let target_uuid = normalized_uuid(&account.uuid);
        let base_id = account.id.clone();
        let core = self.clone();
        let credentials = credentials.clone();
        tokio::spawn(async move {
            loop {
                let (resolved_id, resolved_key) = core
                    .resolve_microsoft_dedup(&target_uuid, &base_id, &base_key)
                    .await;
                let _guard = core.cred_key_locks.lock(&resolved_key).await;
                let p = core.persistent()?;
                let _commit_guard = core.config_commit_lock.lock().await;
                let (rechecked_id, rechecked_key) = core
                    .resolve_microsoft_dedup(&target_uuid, &base_id, &base_key)
                    .await;
                if rechecked_id != resolved_id || rechecked_key != resolved_key {
                    continue;
                }
                let mut saved = account.clone();
                saved.id = resolved_id;
                saved.cred_key = Some(resolved_key.clone());
                let mut candidate = core.config.read().await.clone();
                update_account(&mut candidate, saved.clone(), set_as_default);
                candidate.validate()?;

                let previous = p.auth_store.snapshot(&resolved_key).await?;
                let commit = async {
                    p.auth_store.save(&resolved_key, &credentials).await?;
                    core.commit_config_candidate(candidate, None, false).await
                }
                .await;
                if let Err(err) = commit {
                    return match p.auth_store.restore(&resolved_key, previous).await {
                        Ok(()) => Err(err),
                        Err(cleanup) => {
                            Err(err.with_hint(format!("凭据回滚失败：{}", cleanup.message)))
                        }
                    };
                }
                return Ok(saved);
            }
        })
        .await
        .map_err(|err| DmcError::internal(format!("保存微软登录账号任务失败：{err}")))?
    }

    async fn resolve_microsoft_dedup(
        &self,
        target_uuid: &str,
        fallback_id: &str,
        fallback_key: &str,
    ) -> (String, String) {
        if !target_uuid.is_empty() {
            let cfg = self.config.read().await;
            if let Some(existing) = cfg.accounts.iter().find(|a| {
                a.kind == AccountKind::Microsoft && normalized_uuid(&a.uuid) == target_uuid
            }) {
                let key = existing
                    .cred_key
                    .as_deref()
                    .and_then(|k| normalize_cred_key(k).ok())
                    .map(str::to_owned)
                    .unwrap_or_else(|| fallback_key.to_owned());
                return (existing.id.clone(), key);
            }
        }
        (fallback_id.to_owned(), fallback_key.to_owned())
    }

    /// 获取绑定当前网络/代理状态的微软鉴权提供方；若传入显式 `client_id` 则派生使用该 ID 的提供方实例。
    pub fn microsoft_provider(&self, client_id: Option<&str>) -> DmcResult<MicrosoftAuthProvider> {
        let p = self.persistent()?;
        if let Some(custom_id) = client_id.map(normalize_microsoft_client_id).transpose()? {
            let factory =
                super::bootstrap::build_auth_client_factory(Arc::clone(&p.live_auth_network));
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

    /// 解析生效的微软鉴权提供方（显式参数 -> `config.ms_client_id` -> 环境变量 -> 编译期内置）。
    pub async fn microsoft_provider_effective(
        &self,
        client_id: Option<&str>,
    ) -> DmcResult<MicrosoftAuthProvider> {
        let trimmed = client_id.map(str::trim).filter(|s| !s.is_empty());
        if trimmed.is_some() {
            return self.microsoft_provider(trimmed);
        }
        let configured = self.config.read().await.ms_client_id.clone();
        self.microsoft_provider(configured.as_deref())
    }

    /// 返回当前微软正版登录 Client ID 配置状态与来源（不暴露环境变量/内置值）。
    pub async fn microsoft_auth_status(&self) -> (bool, &'static str, Option<String>) {
        let custom = self
            .config
            .read()
            .await
            .ms_client_id
            .as_deref()
            .and_then(|s| normalize_microsoft_client_id(s).ok().map(str::to_owned));
        if custom.is_some() {
            return (true, "config", custom);
        }
        if std::env::var("DMC_MS_CLIENT_ID")
            .ok()
            .and_then(|v| normalize_microsoft_client_id(&v).ok().map(str::to_owned))
            .is_some()
        {
            return (true, "env", None);
        }
        if option_env!("DMC_MS_CLIENT_ID")
            .and_then(|v| normalize_microsoft_client_id(v).ok())
            .is_some()
        {
            return (true, "builtin", None);
        }
        (false, "none", None)
    }

    pub(super) fn microsoft_provider_for_account(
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
}

pub(super) fn normalize_account_client_id(account: &mut AccountRecord) -> DmcResult<()> {
    if let Some(id) = &mut account.ms_client_id {
        *id = normalize_microsoft_client_id(id)?.to_owned();
    }
    Ok(())
}

fn normalized_uuid(raw: &str) -> String {
    raw.chars()
        .filter(|c| *c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}
