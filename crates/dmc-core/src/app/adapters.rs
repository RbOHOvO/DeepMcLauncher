//! 内部子系统桥接适配器（Internal subsystem adapters）。
//!
//! 将解耦的 `auth` 与 `mc` 接口桥接到安全凭据箱与 SQLite 持久化层：
//! - `VaultAuthCredentialStore`：在单次文件锁与单次 AEAD 加解密事务中批量读写整组账号令牌；
//! - `DbRunLifecycleHook`：通过 Tokio 阻塞池将游戏进程状态同步落库 `active_runs`。

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use super::AppCore;
use crate::auth::{normalize_cred_key, AuthCredentialStore, AuthCredentials};
use crate::error::{DmcError, DmcResult};
use crate::mc::{clones, query_proc_start_time_ns, RunLifecycleHook};
use crate::security::{CredentialVault, Redactor, VaultOp};
use crate::storage::AppDb;
use crate::types::{ActiveRunRecord, AppConfig, RedactedSecret};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoredAuthMeta {
    Microsoft {
        profile_id: Uuid,
        username: String,
        expires_at: i64,
    },
    Yggdrasil {
        api_url: String,
        profile_id: Uuid,
        username: String,
    },
}

/// 将 `auth::AuthCredentialStore` 桥接到加密凭据箱 `CredentialVault` 与脱敏器 `Redactor`。
///
/// 通过 [`CredentialVault::get_many_async`] 与 [`CredentialVault::update_batch_async`]，
/// 在单次 OS 文件锁、单次 AEAD 加解密与单次原子提交内完成整组令牌读写，避免半写与频繁磁盘刷盘。
pub struct VaultAuthCredentialStore {
    vault: Arc<CredentialVault>,
    redactor: Arc<Redactor>,
}

impl fmt::Debug for VaultAuthCredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultAuthCredentialStore")
            .finish_non_exhaustive()
    }
}

impl VaultAuthCredentialStore {
    /// 创建绑定指定凭据箱与全局脱敏器的认证凭据存储适配器。
    pub fn new(vault: Arc<CredentialVault>, redactor: Arc<Redactor>) -> Self {
        Self { vault, redactor }
    }

    fn subkey(key: &str, suffix: &str) -> String {
        format!("{key}:{suffix}")
    }

    fn validate_lookup_key(key: &str) -> DmcResult<()> {
        if key.trim().is_empty() || key.chars().any(char::is_control) {
            return Err(DmcError::invalid_params("Credential key cannot be empty"));
        }
        Ok(())
    }

    /// 在单次原子批次中彻底移除 `key` 关联的全部元数据与令牌条目。
    pub async fn remove(&self, key: &str) -> DmcResult<()> {
        Self::validate_lookup_key(key)?;
        let ops: Vec<VaultOp> = ["meta", "access_token", "refresh_token", "client_token"]
            .into_iter()
            .map(|suffix| VaultOp::remove(Self::subkey(key, suffix)))
            .collect();
        self.vault.update_batch_async(ops).await?;
        Ok(())
    }
}

#[async_trait]
impl AuthCredentialStore for VaultAuthCredentialStore {
    async fn load(&self, key: &str) -> DmcResult<Option<AuthCredentials>> {
        Self::validate_lookup_key(key)?;
        let meta_key = Self::subkey(key, "meta");
        let access_key = Self::subkey(key, "access_token");
        let refresh_key = Self::subkey(key, "refresh_token");
        let client_key = Self::subkey(key, "client_token");

        let mut bundle = self
            .vault
            .get_many_async(vec![
                meta_key.clone(),
                access_key.clone(),
                refresh_key.clone(),
                client_key.clone(),
            ])
            .await?;

        let Some(meta_raw) = bundle.remove(&meta_key) else {
            return Ok(None);
        };
        let meta: StoredAuthMeta = serde_json::from_str(meta_raw.expose_secret())
            .map_err(|_| DmcError::auth_failed("账号凭据元数据已损坏，请重新登录。"))?;

        match meta {
            StoredAuthMeta::Microsoft {
                profile_id,
                username,
                expires_at,
            } => {
                let access_token = bundle
                    .remove(&access_key)
                    .ok_or_else(|| DmcError::auth_failed("微软登录访问令牌缺失，请重新登录。"))?;
                let refresh_token = bundle
                    .remove(&refresh_key)
                    .ok_or_else(|| DmcError::auth_failed("微软登录刷新令牌缺失，请重新登录。"))?;
                self.redactor.register_batch(&[
                    ("mc_token", access_token.expose_secret()),
                    ("refresh_token", refresh_token.expose_secret()),
                ]);
                Ok(Some(AuthCredentials::Microsoft {
                    profile_id,
                    username,
                    access_token,
                    refresh_token,
                    expires_at,
                }))
            }
            StoredAuthMeta::Yggdrasil {
                api_url,
                profile_id,
                username,
            } => {
                let parsed_url = Url::parse(&api_url)
                    .map_err(|_| DmcError::auth_failed("外置登录 API 地址无效，请重新登录。"))?;
                let access_token = bundle
                    .remove(&access_key)
                    .ok_or_else(|| DmcError::auth_failed("外置登录访问令牌缺失，请重新登录。"))?;
                let client_token = bundle
                    .remove(&client_key)
                    .ok_or_else(|| DmcError::auth_failed("外置登录客户端令牌缺失，请重新登录。"))?;
                self.redactor.register_batch(&[
                    ("mc_token", access_token.expose_secret()),
                    ("client_token", client_token.expose_secret()),
                ]);
                Ok(Some(AuthCredentials::Yggdrasil {
                    api_url: parsed_url,
                    profile_id,
                    username,
                    access_token,
                    client_token,
                }))
            }
        }
    }

    async fn save(&self, key: &str, credentials: &AuthCredentials) -> DmcResult<()> {
        let canonical_key = normalize_cred_key(key)?;
        let ops = match credentials {
            AuthCredentials::Microsoft {
                profile_id,
                username,
                access_token,
                refresh_token,
                expires_at,
            } => {
                let encoded_meta = serde_json::to_string(&StoredAuthMeta::Microsoft {
                    profile_id: *profile_id,
                    username: username.clone(),
                    expires_at: *expires_at,
                })?;
                vec![
                    VaultOp::set_tagged(
                        Self::subkey(canonical_key, "access_token"),
                        access_token.clone(),
                        "mc_token",
                    ),
                    VaultOp::set_tagged(
                        Self::subkey(canonical_key, "refresh_token"),
                        refresh_token.clone(),
                        "refresh_token",
                    ),
                    VaultOp::remove(Self::subkey(canonical_key, "client_token")),
                    VaultOp::set_unredacted(
                        Self::subkey(canonical_key, "meta"),
                        RedactedSecret::new(encoded_meta),
                    ),
                ]
            }
            AuthCredentials::Yggdrasil {
                api_url,
                profile_id,
                username,
                access_token,
                client_token,
            } => {
                let encoded_meta = serde_json::to_string(&StoredAuthMeta::Yggdrasil {
                    api_url: api_url.to_string(),
                    profile_id: *profile_id,
                    username: username.clone(),
                })?;
                vec![
                    VaultOp::set_tagged(
                        Self::subkey(canonical_key, "access_token"),
                        access_token.clone(),
                        "mc_token",
                    ),
                    VaultOp::set_tagged(
                        Self::subkey(canonical_key, "client_token"),
                        client_token.clone(),
                        "client_token",
                    ),
                    VaultOp::remove(Self::subkey(canonical_key, "refresh_token")),
                    VaultOp::set_unredacted(
                        Self::subkey(canonical_key, "meta"),
                        RedactedSecret::new(encoded_meta),
                    ),
                ]
            }
        };

        self.vault.update_batch_async(ops).await?;
        Ok(())
    }
}

/// 将 `mc::RunLifecycleHook` 桥接到 SQLite `active_runs` 表（经 `spawn_blocking` 避免阻塞异步工作线程），
/// 并在托管隔离副本试跑正常退出或受控停机时自动触发 `mark_trial_verified`。
pub struct DbRunLifecycleHook {
    db: Arc<AppDb>,
    data_root: Option<PathBuf>,
}

impl fmt::Debug for DbRunLifecycleHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DbRunLifecycleHook").finish_non_exhaustive()
    }
}

impl DbRunLifecycleHook {
    /// 创建绑定指定 `AppDb` 的进程生命周期持久化钩子。
    pub fn new(db: Arc<AppDb>) -> Self {
        Self {
            db,
            data_root: None,
        }
    }

    /// 创建同时绑定 `data_root` 的生命周期钩子，用于副本试跑正常/受控退出后自动验真。
    pub fn with_data_root(db: Arc<AppDb>, data_root: PathBuf) -> Self {
        Self {
            db,
            data_root: Some(data_root),
        }
    }
}

#[async_trait]
impl RunLifecycleHook for DbRunLifecycleHook {
    async fn on_starting(&self, record: &ActiveRunRecord) -> DmcResult<()> {
        let db = Arc::clone(&self.db);
        let run_id = record.run_id.clone();
        let instance_id = record.instance_id.clone();
        let clone_id = record.clone_id.clone();
        tokio::task::spawn_blocking(move || {
            db.insert_run_starting(&run_id, &instance_id, clone_id.as_deref())
        })
        .await
        .map_err(|err| DmcError::internal(format!("DB insert_run_starting task failed: {err}")))?
    }

    async fn on_running(
        &self,
        run_id: &str,
        pid: u32,
        proc_start_time_ns: Option<i64>,
    ) -> DmcResult<()> {
        let db = Arc::clone(&self.db);
        let run_id = run_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let verified_start_ns = proc_start_time_ns
                .filter(|&ns| ns > 0)
                .or_else(|| query_proc_start_time_ns(pid));
            match verified_start_ns {
                Some(start_ns) => db.mark_run_running(&run_id, pid, start_ns),
                // 绝不伪造墙上时钟作为进程启动时间：若 OS 未返回可核验启动时间戳，
                // 仅回填 `pid` 并保持未核实 `STARTING` 态（`proc_start_time_ns = NULL`），防止重启后 PID 复用误放行。
                None => db.record_run_starting_pid(&run_id, pid),
            }
        })
        .await
        .map_err(|err| DmcError::internal(format!("DB on_running task failed: {err}")))?
    }

    async fn on_exited(&self, run_id: &str, exit_code: Option<i32>) -> DmcResult<()> {
        self.on_exited_with_stop(run_id, exit_code, false).await
    }

    async fn on_exited_with_stop(
        &self,
        run_id: &str,
        exit_code: Option<i32>,
        stopped_by_user: bool,
    ) -> DmcResult<()> {
        let db = Arc::clone(&self.db);
        let run_id_owned = run_id.to_owned();
        let exited_run =
            tokio::task::spawn_blocking(move || -> DmcResult<Option<ActiveRunRecord>> {
                db.mark_run_exited_with_outcome(&run_id_owned, exit_code, stopped_by_user)?;
                db.get_run(&run_id_owned)
            })
            .await
            .map_err(|err| {
                DmcError::internal(format!("DB mark_run_exited task failed: {err}"))
            })??;

        // 仅托管 M3 隔离副本在正常退出（exit_code == 0）或受控停机（mc.stop）时自动触发验真。
        if let (Some(data_root), Some(run)) = (&self.data_root, exited_run) {
            if run.is_clone && (run.exit_code == Some(0) || run.stopped_by_user) {
                if let Some(clone_id) = run
                    .clone_id
                    .as_deref()
                    .filter(|cid| clones::has_managed_clone_meta(data_root, cid))
                {
                    if let Err(err) =
                        clones::mark_trial_verified(data_root, clone_id, &run.run_id, &self.db)
                            .await
                    {
                        tracing::warn!(
                            clone_id = %clone_id,
                            run_id = %run.run_id,
                            error = %err,
                            "Auto mark_trial_verified skipped after clone exit"
                        );
                    }
                }
            }
        }
        Ok(())
    }
}

impl AppCore {
    /// 在 `config_commit_lock` 串行提交锁内对最新全局配置做原子增量合并，返回提交后的配置快照。
    ///
    /// 供锁外完成 L2/L3 审批后的 `config.update` 与 `auth.set_default` 使用，彻底避免旧快照覆写并发变更。
    pub async fn mutate_config(
        &self,
        mutate: impl FnOnce(&mut AppConfig) -> DmcResult<()>,
    ) -> DmcResult<AppConfig> {
        self.commit_config_mutation(mutate, None).await?;
        Ok(self.config_snapshot().await)
    }
}
