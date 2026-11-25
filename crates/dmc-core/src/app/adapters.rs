//! Internal integration adapters bridging decoupled `dmc-core` subsystems.
//! 内部桥接适配器：隔离凭据箱与认证存储（`VaultAuthCredentialStore`）及数据库与进程生命周期（`DbRunLifecycleHook`）胶水。

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::sync::Mutex as AsyncMutex;
use url::Url;
use uuid::Uuid;

use crate::auth::{AuthCredentialStore, AuthCredentials};
use crate::error::{DmcError, DmcResult};
use crate::mc::RunLifecycleHook;
use crate::security::{CredentialVault, Redactor};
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
/// Each raw secret token (`access_token`, `refresh_token`, `client_token`) is stored under its own
/// vault entry so `CredentialVault::open` automatically registers every raw token into `Redactor`
/// immediately upon application restart, even before an account is loaded.
pub struct VaultAuthCredentialStore {
    vault: Arc<CredentialVault>,
    redactor: Arc<Redactor>,
    io_lock: AsyncMutex<()>,
}

impl fmt::Debug for VaultAuthCredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultAuthCredentialStore")
            .finish_non_exhaustive()
    }
}

impl VaultAuthCredentialStore {
    pub fn new(vault: Arc<CredentialVault>, redactor: Arc<Redactor>) -> Self {
        Self {
            vault,
            redactor,
            io_lock: AsyncMutex::new(()),
        }
    }

    fn subkey(key: &str, suffix: &str) -> String {
        format!("{key}:{suffix}")
    }

    fn validate_key(key: &str) -> DmcResult<()> {
        if key.trim().is_empty() {
            return Err(DmcError::invalid_params("Credential key cannot be empty"));
        }
        Ok(())
    }

    fn load_token(
        &self,
        key: &str,
        suffix: &str,
        tag: &str,
        msg: &str,
    ) -> DmcResult<RedactedSecret> {
        let token = self
            .vault
            .get(&Self::subkey(key, suffix))?
            .ok_or_else(|| DmcError::auth_failed(msg))?;
        self.redactor.register(tag, token.expose_secret());
        Ok(token)
    }

    fn save_token(
        &self,
        key: &str,
        suffix: &str,
        tag: &str,
        token: &RedactedSecret,
    ) -> DmcResult<()> {
        self.redactor.register(tag, token.expose_secret());
        self.vault.set(&Self::subkey(key, suffix), token.clone())
    }

    /// Removes all stored metadata and token entries associated with `key`.
    pub async fn remove(&self, key: &str) -> DmcResult<()> {
        Self::validate_key(key)?;
        let _guard = self.io_lock.lock().await;
        for suffix in ["meta", "access_token", "refresh_token", "client_token"] {
            let _ = self.vault.remove(&Self::subkey(key, suffix))?;
        }
        Ok(())
    }
}

#[async_trait]
impl AuthCredentialStore for VaultAuthCredentialStore {
    async fn load(&self, key: &str) -> DmcResult<Option<AuthCredentials>> {
        Self::validate_key(key)?;
        let _guard = self.io_lock.lock().await;
        let Some(meta_raw) = self.vault.get(&Self::subkey(key, "meta"))? else {
            return Ok(None);
        };
        let meta: StoredAuthMeta = serde_json::from_str(meta_raw.expose_secret())
            .map_err(|_| DmcError::auth_failed("账号凭据元数据已损坏，请重新登录。"))?;

        match meta {
            StoredAuthMeta::Microsoft {
                profile_id,
                username,
                expires_at,
            } => Ok(Some(AuthCredentials::Microsoft {
                profile_id,
                username,
                access_token: self.load_token(
                    key,
                    "access_token",
                    "mc_token",
                    "微软登录访问令牌缺失，请重新登录。",
                )?,
                refresh_token: self.load_token(
                    key,
                    "refresh_token",
                    "refresh_token",
                    "微软登录刷新令牌缺失，请重新登录。",
                )?,
                expires_at,
            })),
            StoredAuthMeta::Yggdrasil {
                api_url,
                profile_id,
                username,
            } => Ok(Some(AuthCredentials::Yggdrasil {
                api_url: Url::parse(&api_url)
                    .map_err(|_| DmcError::auth_failed("外置登录 API 地址无效，请重新登录。"))?,
                profile_id,
                username,
                access_token: self.load_token(
                    key,
                    "access_token",
                    "mc_token",
                    "外置登录访问令牌缺失，请重新登录。",
                )?,
                client_token: self.load_token(
                    key,
                    "client_token",
                    "client_token",
                    "外置登录客户端令牌缺失，请重新登录。",
                )?,
            })),
        }
    }

    async fn save(&self, key: &str, credentials: &AuthCredentials) -> DmcResult<()> {
        Self::validate_key(key)?;
        let _guard = self.io_lock.lock().await;

        let meta = match credentials {
            AuthCredentials::Microsoft {
                profile_id,
                username,
                access_token,
                refresh_token,
                expires_at,
            } => {
                self.save_token(key, "access_token", "mc_token", access_token)?;
                self.save_token(key, "refresh_token", "refresh_token", refresh_token)?;
                let _ = self.vault.remove(&Self::subkey(key, "client_token"))?;
                StoredAuthMeta::Microsoft {
                    profile_id: *profile_id,
                    username: username.clone(),
                    expires_at: *expires_at,
                }
            }
            AuthCredentials::Yggdrasil {
                api_url,
                profile_id,
                username,
                access_token,
                client_token,
            } => {
                self.save_token(key, "access_token", "mc_token", access_token)?;
                self.save_token(key, "client_token", "client_token", client_token)?;
                let _ = self.vault.remove(&Self::subkey(key, "refresh_token"))?;
                StoredAuthMeta::Yggdrasil {
                    api_url: api_url.to_string(),
                    profile_id: *profile_id,
                    username: username.clone(),
                }
            }
        };

        let encoded = serde_json::to_string(&meta)?;
        self.vault
            .set(&Self::subkey(key, "meta"), RedactedSecret::new(encoded))
    }
}

/// Bridges `mc::RunLifecycleHook` to SQLite `active_runs` in `AppDb`.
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
        self.db.insert_run_starting(
            &record.run_id,
            &record.instance_id,
            record.clone_id.as_deref(),
        )
    }

    async fn on_running(
        &self,
        run_id: &str,
        pid: u32,
        proc_start_time_ns: Option<i64>,
    ) -> DmcResult<()> {
        let start_ns = proc_start_time_ns
            .filter(|&ns| ns > 0)
            .or_else(|| probe_pid_start_time_ns(pid))
            .unwrap_or_else(|| {
                chrono::Utc::now()
                    .timestamp()
                    .saturating_mul(1_000_000_000)
                    .max(1_000_000_000)
            });
        self.db.mark_run_running(run_id, pid, start_ns)
    }

    async fn on_exited(&self, run_id: &str, _exit_code: Option<i32>) -> DmcResult<()> {
        self.db.mark_run_exited(run_id)
    }
}

fn probe_pid_start_time_ns(pid: u32) -> Option<i64> {
    if pid == 0 {
        return None;
    }
    let mut sys = System::new();
    let sys_pid = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[sys_pid]),
        true,
        ProcessRefreshKind::new(),
    );
    sys.process(sys_pid)
        .filter(|p| p.start_time() > 0)
        .map(|p| (p.start_time() as i64).saturating_mul(1_000_000_000))
}
