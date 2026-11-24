use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::sync::{Mutex as AsyncMutex, RwLock};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::auth::offline::OfflineAppearance;
use crate::auth::{
    AuthCredentialStore, AuthCredentials, AuthManager, MicrosoftAuthProvider, MicrosoftEndpoints,
    OfflineAuthProvider, YggdrasilAuthProvider,
};
use crate::error::{DmcError, DmcResult};
use crate::events::{
    AppCapabilitiesEvent, EventBus, McProcessStateEvent, UiSlotItem, TOPIC_APP_CAPABILITIES,
    TOPIC_MC_PROCESS_STATE,
};
use crate::java::{
    detect_rosetta_status, ensure_rosetta_ready, plan_java_runtime, scan_local_javas, HostPlatform,
    JavaMatchRequest,
};
use crate::mc::{
    build_launch_command, LaunchBuildInput, LaunchCommandSpec, LogRedactorFn, ProcessLauncher,
    RunLifecycleHook, SharedPool, VersionJson,
};
use crate::net::{
    DohConfig, DownloaderConfig, MirrorRegistry, MultiSourceDownloader, NetClient, ProxyCredentials,
};
use crate::security::{CredentialVault, RedactionExit, Redactor};
use crate::storage::{AppDb, AppLock, ConfigStore, FsPaths, InstanceLockManager, InstanceStore};
use crate::types::{
    AccountRecord, ActiveRunRecord, AppConfig, InstanceAccountSpec, InstanceConfig,
    JavaInstallPlan, JavaMode, JavaRuntimeInfo, LaunchAuthTokens, LaunchHandle, LaunchRequest,
    LoaderProfilePatch, NetworkSettings, RedactedSecret, RunState,
};

/// Ergonomic alias for the core detached game process manager.
pub type ProcessManager = ProcessLauncher;

const DEFAULT_STOP_GRACE_TIMEOUT: Duration = Duration::from_secs(2);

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

    fn meta_key(key: &str) -> String {
        format!("{key}:meta")
    }

    fn access_token_key(key: &str) -> String {
        format!("{key}:access_token")
    }

    fn refresh_token_key(key: &str) -> String {
        format!("{key}:refresh_token")
    }

    fn client_token_key(key: &str) -> String {
        format!("{key}:client_token")
    }

    fn validate_key(key: &str) -> DmcResult<()> {
        if key.trim().is_empty() {
            return Err(DmcError::invalid_params("Credential key cannot be empty"));
        }
        Ok(())
    }

    /// Removes all stored metadata and token entries associated with `key`.
    pub async fn remove(&self, key: &str) -> DmcResult<()> {
        Self::validate_key(key)?;
        let _guard = self.io_lock.lock().await;
        for subkey in [
            Self::meta_key(key),
            Self::access_token_key(key),
            Self::refresh_token_key(key),
            Self::client_token_key(key),
        ] {
            let _ = self.vault.remove(&subkey)?;
        }
        Ok(())
    }
}

#[async_trait]
impl AuthCredentialStore for VaultAuthCredentialStore {
    async fn load(&self, key: &str) -> DmcResult<Option<AuthCredentials>> {
        Self::validate_key(key)?;
        let _guard = self.io_lock.lock().await;
        let Some(meta_raw) = self.vault.get(&Self::meta_key(key))? else {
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
                let access_token = self
                    .vault
                    .get(&Self::access_token_key(key))?
                    .ok_or_else(|| DmcError::auth_failed("微软登录访问令牌缺失，请重新登录。"))?;
                let refresh_token = self
                    .vault
                    .get(&Self::refresh_token_key(key))?
                    .ok_or_else(|| DmcError::auth_failed("微软登录刷新令牌缺失，请重新登录。"))?;
                self.redactor
                    .register("mc_token", access_token.expose_secret());
                self.redactor
                    .register("refresh_token", refresh_token.expose_secret());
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
                let api_url = Url::parse(&api_url)
                    .map_err(|_| DmcError::auth_failed("外置登录 API 地址无效，请重新登录。"))?;
                let access_token = self
                    .vault
                    .get(&Self::access_token_key(key))?
                    .ok_or_else(|| DmcError::auth_failed("外置登录访问令牌缺失，请重新登录。"))?;
                let client_token = self
                    .vault
                    .get(&Self::client_token_key(key))?
                    .ok_or_else(|| DmcError::auth_failed("外置登录客户端令牌缺失，请重新登录。"))?;
                self.redactor
                    .register("mc_token", access_token.expose_secret());
                self.redactor
                    .register("client_token", client_token.expose_secret());
                Ok(Some(AuthCredentials::Yggdrasil {
                    api_url,
                    profile_id,
                    username,
                    access_token,
                    client_token,
                }))
            }
        }
    }

    async fn save(&self, key: &str, credentials: &AuthCredentials) -> DmcResult<()> {
        Self::validate_key(key)?;
        let _guard = self.io_lock.lock().await;

        match credentials {
            AuthCredentials::Microsoft {
                profile_id,
                username,
                access_token,
                refresh_token,
                expires_at,
            } => {
                self.redactor
                    .register("mc_token", access_token.expose_secret());
                self.redactor
                    .register("refresh_token", refresh_token.expose_secret());

                self.vault
                    .set(&Self::access_token_key(key), access_token.clone())?;
                self.vault
                    .set(&Self::refresh_token_key(key), refresh_token.clone())?;
                let _ = self.vault.remove(&Self::client_token_key(key))?;

                let meta = StoredAuthMeta::Microsoft {
                    profile_id: *profile_id,
                    username: username.clone(),
                    expires_at: *expires_at,
                };
                let encoded = serde_json::to_string(&meta)?;
                self.vault
                    .set(&Self::meta_key(key), RedactedSecret::new(encoded))?;
            }
            AuthCredentials::Yggdrasil {
                api_url,
                profile_id,
                username,
                access_token,
                client_token,
            } => {
                self.redactor
                    .register("mc_token", access_token.expose_secret());
                self.redactor
                    .register("client_token", client_token.expose_secret());

                self.vault
                    .set(&Self::access_token_key(key), access_token.clone())?;
                self.vault
                    .set(&Self::client_token_key(key), client_token.clone())?;
                let _ = self.vault.remove(&Self::refresh_token_key(key))?;

                let meta = StoredAuthMeta::Yggdrasil {
                    api_url: api_url.to_string(),
                    profile_id: *profile_id,
                    username: username.clone(),
                };
                let encoded = serde_json::to_string(&meta)?;
                self.vault
                    .set(&Self::meta_key(key), RedactedSecret::new(encoded))?;
            }
        }
        Ok(())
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

fn load_proxy_credentials(
    vault: &CredentialVault,
    redactor: &Redactor,
    settings: &NetworkSettings,
) -> DmcResult<Option<ProxyCredentials>> {
    let Some(cred_key) = settings
        .proxy_cred_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
    else {
        return Ok(None);
    };

    if let (Some(user), Some(pass)) = (
        vault.get(&format!("{cred_key}:username"))?,
        vault.get(&format!("{cred_key}:password"))?,
    ) {
        redactor.register("proxy_auth", pass.expose_secret());
        return Ok(Some(ProxyCredentials::new(
            user.expose_secret(),
            pass.expose_secret(),
        )));
    }

    if let Some(raw) = vault.get(cred_key)? {
        #[derive(Deserialize)]
        struct RawProxyCreds {
            username: String,
            password: String,
        }
        if let Ok(parsed) = serde_json::from_str::<RawProxyCreds>(raw.expose_secret()) {
            redactor.register("proxy_auth", &parsed.password);
            return Ok(Some(ProxyCredentials::new(
                parsed.username,
                parsed.password,
            )));
        }
        if let Some((user, pass)) = raw.expose_secret().split_once(':') {
            redactor.register("proxy_auth", pass);
            return Ok(Some(ProxyCredentials::new(user, pass)));
        }
    }

    Ok(None)
}

struct PersistentState {
    paths: FsPaths,
    config_store: ConfigStore,
    db: Arc<AppDb>,
    instance_store: InstanceStore,
    vault: Arc<CredentialVault>,
    auth_store: Arc<VaultAuthCredentialStore>,
    auth_manager: Arc<AuthManager>,
    microsoft_auth: Arc<MicrosoftAuthProvider>,
    yggdrasil_auth: Arc<YggdrasilAuthProvider>,
    run_hook: Arc<DbRunLifecycleHook>,
}

/// Central strongly-typed facade of `dmc-core` (zero AI dependencies, INV-01).
///
/// Assembles storage (`FsPaths`, `ConfigStore`, `AppDb`, `InstanceStore`, `InstanceLockManager`),
/// security (`Redactor`, `CredentialVault`), networking (`NetClient`, `MirrorRegistry`,
/// `MultiSourceDownloader`), authentication (`AuthManager`, `VaultAuthCredentialStore`),
/// Java discovery/matching, and detached Minecraft process launching (`ProcessManager`).
#[derive(Clone)]
pub struct AppCore {
    config: Arc<RwLock<AppConfig>>,
    events: EventBus,
    redactor: Arc<Redactor>,
    net_client: NetClient,
    mirrors: Arc<MirrorRegistry>,
    downloader: MultiSourceDownloader,
    instance_locks: InstanceLockManager,
    process_manager: ProcessManager,
    persistent: Option<Arc<PersistentState>>,
}

impl fmt::Debug for AppCore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppCore")
            .field("persistent", &self.persistent.is_some())
            .field("mirrors", &self.mirrors)
            .field("net_client", &self.net_client)
            .finish_non_exhaustive()
    }
}

impl AppCore {
    /// Opens a full persistent `AppCore` anchored at `paths`:
    /// 1. Ensures `<AppDir>` and `<DataRoot>` directory trees and same-volume invariants;
    /// 2. Loads `<AppDir>/config.toml` via `ConfigStore`;
    /// 3. Opens `<AppDir>/app.db` (WAL + 4+1 schema) and reconciles `active_runs` against OS PIDs;
    /// 4. Initializes `InstanceLockManager` and `InstanceStore`;
    /// 5. Initializes `Redactor` and `CredentialVault` (auto-registering all stored secrets);
    /// 6. Initializes `NetClient`, `MirrorRegistry`, and `MultiSourceDownloader` bound to `EventBus`;
    /// 7. Initializes `VaultAuthCredentialStore` and `AuthManager` (Offline + Microsoft + Yggdrasil);
    /// 8. Initializes `DbRunLifecycleHook` and `ProcessManager` with live log redaction.
    pub fn open(paths: FsPaths) -> DmcResult<Self> {
        paths.ensure_app_dirs()?;
        paths.ensure_data_dirs()?;

        let config_store = ConfigStore::new(&paths.app_dir);
        let config = config_store.load()?;

        let db = Arc::new(AppDb::open(paths.db_path())?);
        let instance_locks = InstanceLockManager;
        let instance_store = InstanceStore::new(paths.clone(), Arc::clone(&db))?;

        let redactor = Arc::new(Redactor::default());
        let vault = Arc::new(CredentialVault::open(
            &paths.app_dir,
            Arc::clone(&redactor),
        )?);

        let events = EventBus::default();
        let proxy_creds = load_proxy_credentials(&vault, &redactor, &config.network)?;
        let net_client = NetClient::new(&config.network, proxy_creds.as_ref())?;
        let mirrors = Arc::new(MirrorRegistry::from_settings(&config.mirrors));
        let downloader = MultiSourceDownloader::new(
            net_client.clone(),
            Arc::clone(&mirrors),
            Some(events.clone()),
            DownloaderConfig {
                global_max_concurrency: config.network.max_concurrency.max(1),
                ..DownloaderConfig::default()
            },
        );

        let auth_store = Arc::new(VaultAuthCredentialStore::new(
            Arc::clone(&vault),
            Arc::clone(&redactor),
        ));
        let auth_store_dyn: Arc<dyn AuthCredentialStore> =
            Arc::clone(&auth_store) as Arc<dyn AuthCredentialStore>;
        let microsoft_auth = Arc::new(MicrosoftAuthProvider::new(
            None,
            MicrosoftEndpoints::default(),
            reqwest::Client::builder(),
            Arc::clone(&auth_store_dyn),
        )?);
        let authlib_jar = paths.data_root.join("pool/tools/authlib-injector.jar");
        let yggdrasil_auth = Arc::new(YggdrasilAuthProvider::new(
            reqwest::Client::builder(),
            auth_store_dyn,
            authlib_jar,
        )?);
        let auth_manager = Arc::new(AuthManager::new(
            Arc::clone(&microsoft_auth) as Arc<dyn crate::traits::AuthProvider>,
            Arc::clone(&yggdrasil_auth) as Arc<dyn crate::traits::AuthProvider>,
        )?);

        let run_hook = Arc::new(DbRunLifecycleHook::new(Arc::clone(&db)));
        let process_manager = ProcessManager::new(events.clone());

        Ok(Self {
            config: Arc::new(RwLock::new(config)),
            events,
            redactor,
            net_client,
            mirrors,
            downloader,
            instance_locks,
            process_manager,
            persistent: Some(Arc::new(PersistentState {
                paths,
                config_store,
                db,
                instance_store,
                vault,
                auth_store,
                auth_manager,
                microsoft_auth,
                yggdrasil_auth,
                run_hook,
            })),
        })
    }

    /// Lightweight non-persistent constructor for basic unit tests and skeleton CLI status checks.
    pub fn new(config: AppConfig) -> Self {
        let events = EventBus::default();
        let redactor = Arc::new(Redactor::default());
        let net_client = NetClient::new(&config.network, None).unwrap_or_else(|_| {
            NetClient::new(&NetworkSettings::default(), None)
                .expect("default direct NetClient initializes")
        });
        let mirrors = Arc::new(MirrorRegistry::from_settings(&config.mirrors));
        let downloader = MultiSourceDownloader::new(
            net_client.clone(),
            Arc::clone(&mirrors),
            Some(events.clone()),
            DownloaderConfig {
                global_max_concurrency: config.network.max_concurrency.max(1),
                ..DownloaderConfig::default()
            },
        );
        let process_manager = ProcessManager::new(events.clone());

        Self {
            config: Arc::new(RwLock::new(config)),
            events,
            redactor,
            net_client,
            mirrors,
            downloader,
            instance_locks: InstanceLockManager,
            process_manager,
            persistent: None,
        }
    }

    /// Lightweight default constructor (non-persistent; use [`AppCore::open`] for full storage).
    pub fn with_defaults() -> Self {
        Self::new(AppConfig::default())
    }

    fn persistent(&self) -> DmcResult<&Arc<PersistentState>> {
        self.persistent.as_ref().ok_or_else(|| {
            DmcError::internal(
                "AppCore was initialized without persistent storage; call AppCore::open(paths)",
            )
        })
    }

    // ── Core Service Accessors ───────────────────────────────────────────────

    pub fn events(&self) -> &EventBus {
        &self.events
    }

    pub fn redactor(&self) -> &Arc<Redactor> {
        &self.redactor
    }

    pub fn net_client(&self) -> &NetClient {
        &self.net_client
    }

    pub fn mirrors(&self) -> &Arc<MirrorRegistry> {
        &self.mirrors
    }

    pub fn downloader(&self) -> &MultiSourceDownloader {
        &self.downloader
    }

    pub fn process_manager(&self) -> &ProcessManager {
        &self.process_manager
    }

    pub fn instance_locks(&self) -> InstanceLockManager {
        self.instance_locks
    }

    pub fn paths(&self) -> DmcResult<&FsPaths> {
        Ok(&self.persistent()?.paths)
    }

    pub fn db(&self) -> DmcResult<&Arc<AppDb>> {
        Ok(&self.persistent()?.db)
    }

    pub fn vault(&self) -> DmcResult<&Arc<CredentialVault>> {
        Ok(&self.persistent()?.vault)
    }

    pub fn auth_manager(&self) -> DmcResult<&Arc<AuthManager>> {
        Ok(&self.persistent()?.auth_manager)
    }

    pub fn auth_store(&self) -> DmcResult<&Arc<VaultAuthCredentialStore>> {
        Ok(&self.persistent()?.auth_store)
    }

    pub fn microsoft_auth(&self) -> DmcResult<&Arc<MicrosoftAuthProvider>> {
        Ok(&self.persistent()?.microsoft_auth)
    }

    pub fn yggdrasil_auth(&self) -> DmcResult<&Arc<YggdrasilAuthProvider>> {
        Ok(&self.persistent()?.yggdrasil_auth)
    }

    /// Acquires the single-writer OS lock `<AppDir>/run/app.lock` for desktop/CLI host lifetime.
    pub fn acquire_app_lock(&self) -> DmcResult<AppLock> {
        AppLock::acquire(&self.paths()?.app_dir)
    }

    /// Returns the root directory of an instance (`<DataRoot>/instances/<instance_id>`).
    pub fn instance_dir(&self, instance_id: &str) -> DmcResult<PathBuf> {
        Ok(self.paths()?.instances_dir().join(instance_id))
    }

    // ── Config, Mirrors & Capabilities ───────────────────────────────────────

    pub async fn config_snapshot(&self) -> AppConfig {
        self.config.read().await.clone()
    }

    pub async fn replace_config(&self, next: AppConfig) {
        let caps = Self::build_capabilities(&next);
        self.mirrors.apply_settings(&next.mirrors);
        self.net_client
            .limiter()
            .set_limit_bytes_per_sec(next.network.speed_limit_bytes_per_sec);
        self.net_client
            .set_doh_config(DohConfig::from_network_settings(&next.network));
        {
            let mut guard = self.config.write().await;
            if let Some(p) = &self.persistent {
                let _ = p.config_store.save(&next);
            }
            *guard = next;
        }
        self.events.publish_typed(TOPIC_APP_CAPABILITIES, &caps);
    }

    /// Persists `next` to `config.toml`, applies mirror/network updates, and broadcasts capabilities.
    pub async fn save_config(&self, next: AppConfig) -> DmcResult<()> {
        let caps = Self::build_capabilities(&next);
        {
            let mut guard = self.config.write().await;
            if let Some(p) = &self.persistent {
                p.config_store.save(&next)?;
            }
            self.mirrors.apply_settings(&next.mirrors);
            self.net_client
                .limiter()
                .set_limit_bytes_per_sec(next.network.speed_limit_bytes_per_sec);
            self.net_client
                .set_doh_config(DohConfig::from_network_settings(&next.network));
            *guard = next;
        }
        self.events.publish_typed(TOPIC_APP_CAPABILITIES, &caps);
        Ok(())
    }

    /// Hot-toggles a download mirror (`"bmclapi"` / `"mojang"`):
    /// updates `config.toml`, immediately cancels that mirror's in-flight connections when disabled,
    /// and broadcasts `TOPIC_APP_CAPABILITIES`.
    pub async fn set_mirror_enabled(&self, mirror_id: &str, enabled: bool) -> DmcResult<()> {
        if self.mirrors.mirror_cancel_token(mirror_id).is_none() {
            return Err(DmcError::not_found(format!(
                "download mirror '{mirror_id}' is not registered"
            )));
        }

        let caps = {
            let mut guard = self.config.write().await;
            let mut next = guard.clone();
            match mirror_id {
                "bmclapi" => next.mirrors.bmclapi.enabled = enabled,
                "mojang" => next.mirrors.mojang.enabled = enabled,
                _ => {}
            }
            if let Some(p) = &self.persistent {
                p.config_store.save(&next)?;
            }
            let caps = Self::build_capabilities(&next);
            *guard = next;
            caps
        };

        self.mirrors.set_mirror_enabled(mirror_id, enabled);
        self.events.publish_typed(TOPIC_APP_CAPABILITIES, &caps);
        Ok(())
    }

    pub async fn capabilities_snapshot(&self) -> AppCapabilitiesEvent {
        let cfg = self.config.read().await;
        Self::build_capabilities(&cfg)
    }

    fn build_capabilities(cfg: &AppConfig) -> AppCapabilitiesEvent {
        let mut features = BTreeMap::new();
        features.insert("ai_workbench".to_string(), cfg.ai_enabled);
        features.insert("bmclapi_mirror".to_string(), cfg.mirrors.bmclapi.enabled);
        features.insert("mojang_mirror".to_string(), cfg.mirrors.mojang.enabled);
        features.insert("doh".to_string(), cfg.network.doh_enabled);

        let mut ui_slots = Vec::new();
        if cfg.ai_enabled {
            ui_slots.push(UiSlotItem {
                slot: "topbar.right".to_string(),
                widget_id: "ai.drawer_toggle".to_string(),
                order: 10,
            });
        }

        AppCapabilitiesEvent { features, ui_slots }
    }

    // ── Instance Operations (Single-Instance Lock + mutation_rev) ────────────

    pub async fn create_instance(&self, config: &InstanceConfig) -> DmcResult<()> {
        self.persistent()?
            .instance_store
            .create_instance(config)
            .await
    }

    pub fn list_instances(&self) -> DmcResult<Vec<InstanceConfig>> {
        self.persistent()?.instance_store.list_instances()
    }

    pub fn load_instance(&self, id: &str) -> DmcResult<InstanceConfig> {
        self.persistent()?.instance_store.load_instance(id)
    }

    /// Saves `instance.toml` under `InstanceLockManager::acquire_for_write(id, &db)`:
    /// rejects writes with `INSTANCE_BUSY` while any live or unverified `STARTING` process exists,
    /// verifies optimistic `mutation_rev`, writes pre-snapshot + `pending_op.json`, and increments `mutation_rev`.
    pub async fn save_instance(&self, config: &mut InstanceConfig) -> DmcResult<()> {
        self.persistent()?
            .instance_store
            .save_instance_atomic(config)
            .await
    }

    pub async fn recover_instance_config(&self, id: &str) -> DmcResult<bool> {
        self.persistent()?
            .instance_store
            .recover_instance_config(id)
            .await
    }

    /// Destructive deletion primitive; caller MUST enforce desktop L3 human approval beforehand.
    pub async fn delete_instance_after_approval(&self, id: &str) -> DmcResult<()> {
        self.persistent()?
            .instance_store
            .delete_instance_dir(id)
            .await
    }

    // ── Account & Authentication Operations ──────────────────────────────────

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

    // ── Java Discovery & Metadata-Driven Matching ────────────────────────────

    pub async fn probe_local_java(&self) -> DmcResult<Vec<JavaRuntimeInfo>> {
        let data_root = self
            .persistent
            .as_ref()
            .map(|p| p.paths.data_root.as_path());
        Ok(scan_local_javas(data_root).await)
    }

    pub async fn match_java_for_mc(
        &self,
        mc_version: &str,
        required_major: u32,
        component_name: Option<&str>,
    ) -> DmcResult<JavaInstallPlan> {
        let installed = self.probe_local_java().await?;
        self.match_java_with_installed(mc_version, required_major, component_name, &installed)
    }

    pub fn match_java_with_installed(
        &self,
        mc_version: &str,
        required_major: u32,
        component_name: Option<&str>,
        installed: &[JavaRuntimeInfo],
    ) -> DmcResult<JavaInstallPlan> {
        let host = HostPlatform::current();
        plan_java_runtime(
            &JavaMatchRequest {
                mc_version: mc_version.to_string(),
                required_java_major: required_major,
                mojang_component: component_name.map(str::to_string),
                host,
            },
            installed,
        )
    }

    // ── Process Launching & Lifecycle Control ────────────────────────────────

    fn log_redactor_fn(&self) -> LogRedactorFn {
        let redactor = Arc::clone(&self.redactor);
        Arc::new(move |line: &str| redactor.redact_for_exit(RedactionExit::GameLog, line))
    }

    /// Launches a custom command bound to an instance under the exact same `InstanceLockManager`
    /// mutex used by `save_instance`, registering `STARTING` -> `RUNNING` -> `EXITED` in `AppDb`
    /// and streaming real-time `Redactor`-scrubbed logs to `.dmc/game_logs/<run_id>.log`.
    pub async fn launch_custom_command_for_instance(
        &self,
        instance_id: &str,
        clone_id: Option<&str>,
        spec: &LaunchCommandSpec,
        extra_secrets: Vec<String>,
        force_multi_launch: bool,
    ) -> DmcResult<LaunchHandle> {
        let p = self.persistent()?;
        let _guard = if clone_id.is_none() && !force_multi_launch {
            self.instance_locks
                .acquire_for_write(instance_id, &p.db)
                .await?
        } else {
            self.instance_locks.acquire(instance_id).await?
        };

        let _instance = p.instance_store.load_instance(instance_id)?;
        let mut effective_spec = spec.clone();
        if effective_spec.working_dir.as_os_str().is_empty() {
            effective_spec.working_dir = match clone_id {
                Some(cid) => p.paths.data_root.join("clones").join(cid),
                None => p.paths.instances_dir().join(instance_id),
            };
        }

        let hook: Arc<dyn RunLifecycleHook> = Arc::clone(&p.run_hook) as Arc<dyn RunLifecycleHook>;
        self.process_manager
            .spawn_process(
                instance_id,
                clone_id,
                &effective_spec,
                extra_secrets,
                self.log_redactor_fn(),
                hook,
            )
            .await
    }

    /// Full Minecraft launch pipeline:
    /// resolves auth tokens and Java runtime, builds the sanitized JVM launch command, then
    /// acquires the instance lock to atomically register `STARTING` and spawn the detached process.
    pub async fn launch_instance(
        &self,
        request: &LaunchRequest,
        version: &VersionJson,
        loader_patch: Option<&LoaderProfilePatch>,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchHandle> {
        let p = self.persistent()?;
        let instance = p.instance_store.load_instance(&request.instance_id)?;

        let auth = self
            .prepare_launch_auth(
                &request.instance_id,
                request.account_id_override.as_deref(),
                cancel,
            )
            .await?;

        let host = HostPlatform::current();
        let java_path = if instance.runtime.java_mode == JavaMode::Custom
            && !instance.runtime.java_path.trim().is_empty()
        {
            PathBuf::from(&instance.runtime.java_path)
        } else {
            let plan = self
                .match_java_for_mc(
                    &instance.game.mc_version,
                    version.required_java_major(),
                    version.java_component(),
                )
                .await?;
            if plan.requires_rosetta {
                let status = detect_rosetta_status(host);
                ensure_rosetta_ready(&plan, &status)?;
            }
            plan.existing_match.map(|j| j.path).ok_or_else(|| {
                DmcError::not_found(format!(
                    "No local Java {} ({:?}) runtime found for Minecraft {}",
                    plan.required_major, plan.target_arch, instance.game.mc_version
                ))
            })?
        };

        let is_clone = request.clone_id.is_some();
        let game_dir = match request.clone_id.as_deref() {
            Some(cid) => p.paths.data_root.join("clones").join(cid),
            None => p.paths.instances_dir().join(&instance.id),
        };
        let pool = SharedPool::from_data_root(&p.paths.data_root);

        let mut sys = System::new();
        sys.refresh_memory();
        let system_total_memory_mb = Some(sys.total_memory() / (1024 * 1024));

        let spec = build_launch_command(&LaunchBuildInput {
            instance: &instance,
            game_dir: &game_dir,
            is_clone,
            java_path,
            pool: &pool,
            version,
            loader_patch,
            auth: &auth,
            host,
            system_total_memory_mb,
            quick_play_override: request.quick_play_server.as_deref(),
        })?;

        let extra_secrets = if auth.access_token.is_empty() || auth.access_token == "0" {
            Vec::new()
        } else {
            vec![auth.access_token.clone()]
        };

        self.launch_custom_command_for_instance(
            &request.instance_id,
            request.clone_id.as_deref(),
            &spec,
            extra_secrets,
            request.force_multi_launch,
        )
        .await
    }

    /// Gracefully stops a running process and waits until logs are flushed and `active_runs`
    /// transitions to `EXITED`.
    pub async fn stop_run(&self, run_id: &str) -> DmcResult<()> {
        self.stop_run_with_timeout(run_id, DEFAULT_STOP_GRACE_TIMEOUT)
            .await
    }

    /// Gracefully stops a running process with a custom `grace_timeout` before force-killing.
    pub async fn stop_run_with_timeout(
        &self,
        run_id: &str,
        grace_timeout: Duration,
    ) -> DmcResult<()> {
        let mut rx = self.events.subscribe();
        self.process_manager.stop_run(run_id, grace_timeout).await?;

        let deadline = tokio::time::Instant::now() + grace_timeout + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if !self
                .process_manager
                .active_run_ids()
                .await
                .iter()
                .any(|id| id == run_id)
            {
                let still_in_db = self
                    .persistent
                    .as_ref()
                    .and_then(|p| p.db.list_non_exited_runs().ok())
                    .is_some_and(|runs| runs.iter().any(|r| r.run_id == run_id));
                if !still_in_db {
                    return Ok(());
                }
            }

            if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
                if env.topic == TOPIC_MC_PROCESS_STATE {
                    if let Ok(state_ev) = serde_json::from_value::<McProcessStateEvent>(env.payload)
                    {
                        if state_ev.run_id == run_id && state_ev.state == RunState::Exited {
                            return Ok(());
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
