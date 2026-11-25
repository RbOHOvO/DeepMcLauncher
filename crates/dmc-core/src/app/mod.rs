//! Application facade (`AppCore`) assembling all `dmc-core` subsystems without AI dependencies (INV-01).
//! 应用总装门面（零 AI 依赖）：统一装配存储、安全、网络下载、认证、Java 探测与进程启动模块。
//!
//! Submodule layout / 子模块导览:
//! - `adapters`: internal glue bridging `CredentialVault` -> `AuthCredentialStore` and `AppDb` -> `RunLifecycleHook`.
//! - `instances`: `config.toml` / mirror hot-toggle / capabilities broadcast and lock-protected instance CRUD.
//! - `accounts`: offline, Microsoft, and Yggdrasil account registration, encrypted credential sync, and launch auth.
//! - `launch`: metadata-driven Java discovery/matching, single-instance-locked launch, and graceful stop.

mod accounts;
mod adapters;
mod instances;
mod launch;

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::RwLock;

use crate::auth::{
    AuthCredentialStore, AuthManager, MicrosoftAuthProvider, MicrosoftEndpoints,
    YggdrasilAuthProvider,
};
use crate::error::{DmcError, DmcResult};
use crate::events::EventBus;
use crate::mc::ProcessLauncher;
use crate::net::{DownloaderConfig, MirrorRegistry, MultiSourceDownloader, NetClient};
use crate::security::{CredentialVault, Redactor};
use crate::storage::{AppDb, AppLock, ConfigStore, FsPaths, InstanceLockManager, InstanceStore};
use crate::types::{AppConfig, NetworkSettings};

pub use adapters::{DbRunLifecycleHook, VaultAuthCredentialStore};

/// Ergonomic alias for the core detached game process manager.
pub type ProcessManager = ProcessLauncher;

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
    /// Opens a full persistent `AppCore` anchored at `paths`: initializes dual-root directories,
    /// `config.toml`, WAL `app.db` (with startup `active_runs` reconciliation), `InstanceStore`,
    /// `Redactor` + `CredentialVault`, `NetClient` + `MultiSourceDownloader`, `AuthManager`, and `ProcessManager`.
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
        let proxy_creds = instances::load_proxy_credentials(&vault, &redactor, &config.network)?;
        let net_client = NetClient::new(&config.network, proxy_creds.as_ref())?;
        let mirrors = Arc::new(MirrorRegistry::from_settings(&config.mirrors));
        let downloader = build_downloader(&net_client, &mirrors, &events, &config);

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
        let downloader = build_downloader(&net_client, &mirrors, &events, &config);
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
}

fn build_downloader(
    net_client: &NetClient,
    mirrors: &Arc<MirrorRegistry>,
    events: &EventBus,
    config: &AppConfig,
) -> MultiSourceDownloader {
    MultiSourceDownloader::new(
        net_client.clone(),
        Arc::clone(mirrors),
        Some(events.clone()),
        DownloaderConfig {
            global_max_concurrency: config.network.max_concurrency.max(1),
            ..DownloaderConfig::default()
        },
    )
}
