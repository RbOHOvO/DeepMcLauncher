//! Internal integration adapters bridging decoupled `dmc-core` subsystems.
//! 内部桥接适配器：凭据箱单事务批量读写（`VaultAuthCredentialStore`）与阻塞池数据库进程生命周期钩子（`DbRunLifecycleHook`）。

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::auth::{normalize_cred_key, AuthCredentialStore, AuthCredentials};
use crate::error::{DmcError, DmcResult};
use crate::mc::{query_proc_start_time_ns, RunLifecycleHook};
use crate::security::{CredentialVault, Redactor, VaultOp};
use crate::storage::AppDb;
use crate::types::{ActiveRunRecord, RedactedSecret};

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

/// Bridges `auth::AuthCredentialStore` to `security::CredentialVault` and `security::Redactor`.
///
/// Uses [`CredentialVault::get_many_async`] and [`CredentialVault::update_batch_async`] so an entire
/// account credential bundle is read, updated, or deleted under a single OS file lock, single AEAD
/// decryption, and single write-through commit on Tokio's blocking pool (A5, B2, B4).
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

    /// Atomically removes all stored metadata and token entries associated with `key`.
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

/// Bridges `mc::RunLifecycleHook` to SQLite `active_runs` in `AppDb` via `spawn_blocking` (B2).
pub struct DbRunLifecycleHook {
    db: Arc<AppDb>,
}

impl fmt::Debug for DbRunLifecycleHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DbRunLifecycleHook").finish_non_exhaustive()
    }
}

impl DbRunLifecycleHook {
    pub fn new(db: Arc<AppDb>) -> Self {
        Self { db }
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
                // A3: Never fabricate a wall-clock timestamp; record `pid` while keeping the row
                // in unverified `STARTING` state (`proc_start_time_ns = NULL`).
                None => db.record_run_starting_pid(&run_id, pid),
            }
        })
        .await
        .map_err(|err| DmcError::internal(format!("DB on_running task failed: {err}")))?
    }

    async fn on_exited(&self, run_id: &str, _exit_code: Option<i32>) -> DmcResult<()> {
        let db = Arc::clone(&self.db);
        let run_id = run_id.to_owned();
        tokio::task::spawn_blocking(move || db.mark_run_exited(&run_id))
            .await
            .map_err(|err| DmcError::internal(format!("DB mark_run_exited task failed: {err}")))?
    }
}
