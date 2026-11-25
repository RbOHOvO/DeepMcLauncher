//! Application facade (`AppCore`) assembling all `dmc-core` subsystems without AI dependencies (INV-01).
//! 应用总装门面（零 AI 依赖）：持有 `AppLock` 单写者锁，统一装配存储、安全、网络下载、认证、Java 与启动模块。
//!
//! Submodule layout / 子模块导览:
//! - `adapters`: internal glue bridging `CredentialVault` -> `AuthCredentialStore` and `AppDb` -> `RunLifecycleHook`.
//! - `instances`: serialized `config.toml` commit, zero-split-brain hot-reload, and locked instance CRUD.
//! - `accounts`: offline, Microsoft, and Yggdrasil account registration, canonical `cred_key` sync, and launch auth.
//! - `java_tools`: metadata-driven Java probing/matching and `authlib-injector.jar` preparation.
//! - `launch`: trusted target resolution, `acquire_for_clone` / `acquire_for_write` launch, and verified stop.

mod accounts;
mod adapters;
mod instances;
mod java_tools;
mod launch;

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, RwLock as StdRwLock};

use tokio::sync::{Mutex as AsyncMutex, RwLock};

use crate::auth::{
    auth_client_builder_for_network, AuthClientBuilderFactory, AuthCredentialStore, AuthManager,
    MicrosoftAuthProvider, MicrosoftEndpoints, YggdrasilAuthProvider,
};
use crate::error::{DmcError, DmcResult};
use crate::events::EventBus;
use crate::mc::ProcessLauncher;
use crate::net::{
    DownloaderConfig, MirrorRegistry, MultiSourceDownloader, NetClient, ProxyCredentials,
};
use crate::security::{CredentialVault, Redactor};
use crate::storage::{
    validate_id, AppDb, AppLock, ConfigStore, FsPaths, InstanceLockManager, InstanceStore,
};
use crate::types::{AppConfig, NetworkSettings};

pub use adapters::{DbRunLifecycleHook, VaultAuthCredentialStore};

/// Ergonomic alias for the core detached game process manager.
pub type ProcessManager = ProcessLauncher;

pub(super) type LiveAuthNetworkState = Arc<StdRwLock<(NetworkSettings, Option<ProxyCredentials>)>>;

pub(super) struct PersistentState {
    /// Held for the entire lifetime of persistent `AppCore` clones (A4).
    pub(super) _app_lock: AppLock,
    pub(super) paths: FsPaths,
    pub(super) config_store: ConfigStore,
    pub(super) db: Arc<AppDb>,
    pub(super) instance_store: InstanceStore,
    pub(super) vault: Arc<CredentialVault>,
    pub(super) auth_store: Arc<VaultAuthCredentialStore>,
    pub(super) auth_manager: Arc<AuthManager>,
    pub(super) microsoft_auth: Arc<MicrosoftAuthProvider>,
    pub(super) yggdrasil_auth: Arc<YggdrasilAuthProvider>,
    pub(super) live_auth_network: LiveAuthNetworkState,
    pub(super) run_hook: Arc<DbRunLifecycleHook>,
}

/// Central strongly-typed facade of `dmc-core` (zero AI dependencies, INV-01).
#[derive(Clone)]
pub struct AppCore {
    config: Arc<RwLock<AppConfig>>,
    config_commit_lock: Arc<AsyncMutex<()>>,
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
    /// 1. Ensures `<AppDir>` and immediately acquires `<AppDir>/run/app.lock` (`AppLock`, A4);
    /// 2. Loads & validates `config.toml`;
    /// 3. Opens WAL `app.db` (reconciling `active_runs`) and `InstanceStore` (initializing `<DataRoot>` once, C1);
    /// 4. Sweeps any interrupted `.deleting-*` instance tombstones (`recover_pending_deletions`, A11);
    /// 5. Opens `CredentialVault` and wires hot-swappable proxy-aware `NetClient`, `MultiSourceDownloader`,
    ///    `MicrosoftAuthProvider`, and `YggdrasilAuthProvider` (A17).
    pub fn open(paths: FsPaths) -> DmcResult<Self> {
        paths.ensure_app_dirs()?;
        let app_lock = AppLock::acquire(&paths.app_dir)?;

        let config_store = ConfigStore::new(&paths.app_dir);
        let config = config_store.load()?;

        let db = Arc::new(AppDb::open(paths.db_path())?);
        let instance_locks = InstanceLockManager;
        let instance_store = InstanceStore::new(paths.clone(), Arc::clone(&db))?;
        instance_store.recover_pending_deletions()?;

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

        let live_auth_network: LiveAuthNetworkState =
            Arc::new(StdRwLock::new((config.network.clone(), proxy_creds)));
        let auth_factory = build_auth_client_factory(Arc::clone(&live_auth_network));
        let microsoft_auth = Arc::new(MicrosoftAuthProvider::with_client_factory(
            None,
            MicrosoftEndpoints::default(),
            Arc::clone(&auth_factory),
            Arc::clone(&auth_store_dyn),
        )?);
        let authlib_jar = paths.data_root.join("pool/tools/authlib-injector.jar");
        let yggdrasil_auth = Arc::new(YggdrasilAuthProvider::with_client_factory(
            auth_factory,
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
            config_commit_lock: Arc::new(AsyncMutex::new(())),
            events,
            redactor,
            net_client,
            mirrors,
            downloader,
            instance_locks,
            process_manager,
            persistent: Some(Arc::new(PersistentState {
                _app_lock: app_lock,
                paths,
                config_store,
                db,
                instance_store,
                vault,
                auth_store,
                auth_manager,
                microsoft_auth,
                yggdrasil_auth,
                live_auth_network,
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
            config_commit_lock: Arc::new(AsyncMutex::new(())),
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

    pub(super) fn persistent(&self) -> DmcResult<&Arc<PersistentState>> {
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

    /// Attempts to acquire `<AppDir>/run/app.lock` directly (note `AppCore::open` already holds it).
    pub fn acquire_app_lock(&self) -> DmcResult<AppLock> {
        AppLock::acquire(&self.paths()?.app_dir)
    }

    /// Returns the validated root directory of an instance (`<DataRoot>/instances/<instance_id>`, A1).
    pub fn instance_dir(&self, instance_id: &str) -> DmcResult<PathBuf> {
        validate_id(instance_id)?;
        Ok(self.paths()?.instances_dir().join(instance_id))
    }
}

fn build_auth_client_factory(state: LiveAuthNetworkState) -> AuthClientBuilderFactory {
    Arc::new(move || {
        let guard = state.read().unwrap_or_else(|e| e.into_inner());
        let (ref network, ref proxy_creds) = *guard;
        let auth_pair = proxy_creds
            .as_ref()
            .map(|c| (c.username.as_str(), &c.password));
        auth_client_builder_for_network(network, auth_pair)
    })
}

fn build_downloader(
    net_client: &NetClient,
    mirrors: &Arc<MirrorRegistry>,
    events: &EventBus,
    config: &AppConfig,
) -> MultiSourceDownloader {
    let clamped_conc = config.network.max_concurrency.clamp(
        NetworkSettings::MIN_CONCURRENCY,
        NetworkSettings::MAX_CONCURRENCY,
    );
    MultiSourceDownloader::new(
        net_client.clone(),
        Arc::clone(mirrors),
        Some(events.clone()),
        DownloaderConfig {
            global_max_concurrency: clamped_conc,
            ..DownloaderConfig::default()
        },
    )
}
