//! 构造持久化与临时 AppCore，按启动顺序装配存储、网络和认证服务。

use std::sync::{Arc, RwLock as StdRwLock};

use tokio::sync::{Mutex as AsyncMutex, RwLock};

use crate::auth::{
    auth_client_builder_for_network, AuthClientBuilderFactory, AuthCredentialStore, AuthManager,
    KeyedRefreshLocks, MicrosoftAuthProvider, MicrosoftEndpoints, YggdrasilAuthProvider,
};
use crate::events::EventBus;
use crate::net::{DownloaderConfig, MirrorRegistry, MultiSourceDownloader, NetClient};
use crate::security::{CredentialVault, Redactor};
use crate::storage::{
    AppDb, AppLock, ConfigStore, FsPaths, InstallRegistry, InstanceLockManager, InstanceStore,
};
use crate::types::{AppConfig, NetworkSettings};
use crate::DmcResult;

use super::{
    instances, java_tools, meta_cache, AppCore, DbRunLifecycleHook, LiveAuthNetworkState,
    PersistentState, ProcessManager, VaultAuthCredentialStore,
};

impl AppCore {
    /// 在指定双根目录 `paths` 上打开完整持久化 `AppCore`：
    /// 1. 初始化 `<AppDir>` 并立即抢占 `<AppDir>/run/app.lock`（防止双开写穿）；
    /// 2. 加载并校验 `config.toml`；
    /// 3. 打开 WAL `app.db`（启动期对账 `active_runs`）并初始化 `InstanceStore`，清扫上次中断残留的 `.deleting-*` 墓碑目录；
    /// 4. 解锁 `CredentialVault` 自动注册内存脱敏词典，并装配支持代理热重载的下载器与三类登录提供方。
    pub fn open(paths: FsPaths) -> DmcResult<Self> {
        paths.ensure_app_dirs()?;
        // 必须在打开 SQLite 与写实例存储前先拿住进程级单写者锁，避免双进程并发损坏状态。
        let app_lock = AppLock::acquire(&paths.app_dir)?;

        let config_store = ConfigStore::new(&paths.app_dir);
        let config = config_store.load()?;

        let db = Arc::new(AppDb::open_for_paths(&paths)?);
        let instance_locks = InstanceLockManager;
        let events = EventBus::default();
        let instance_store =
            InstanceStore::new(paths.clone(), Arc::clone(&db))?.with_events(events.clone());
        // 补清上次删除实例中途崩溃留下的 `.deleting-*` 目录，避免残留垃圾占位。
        instance_store.recover_pending_deletions()?;
        crate::mc::clones::sweep_discarded(&paths.data_root)?;
        instance_store.recover_journals_on_open()?;

        let redactor = Arc::new(Redactor::default());
        let vault = Arc::new(CredentialVault::open(
            &paths.app_dir,
            Arc::clone(&redactor),
        )?);

        super::accounts::recover_credential_cleanups(&db, &config, &vault)?;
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

        // 通过共享读写状态向登录工厂动态暴露最新代理/网络配置，确保热改配置后 Auth 客户端同步生效。
        let live_auth_network: LiveAuthNetworkState =
            Arc::new(StdRwLock::new((config.network.clone(), proxy_creds)));
        let auth_factory = build_auth_client_factory(Arc::clone(&live_auth_network));
        let microsoft_auth = Arc::new(MicrosoftAuthProvider::with_client_factory(
            None,
            MicrosoftEndpoints::default(),
            Arc::clone(&auth_factory),
            Arc::clone(&auth_store_dyn),
        )?);
        let authlib_jar = java_tools::managed_injector_path(&paths.data_root);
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

        let core = Self {
            config: Arc::new(RwLock::new(config)),
            config_commit_lock: Arc::new(AsyncMutex::new(())),
            cred_key_locks: KeyedRefreshLocks::default(),
            events,
            redactor,
            net_client,
            mirrors,
            downloader,
            instance_locks,
            install_registry: InstallRegistry::default(),
            process_manager,
            meta_cache: meta_cache::MetaCache::default(),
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
        };
        core.sweep_pending_instance_cleanups();
        Ok(core)
    }

    /// 轻量级非持久化构造函数（仅用于单元测试与骨架 CLI 状态查询，不占用磁盘锁）。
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
            cred_key_locks: KeyedRefreshLocks::default(),
            events,
            redactor,
            net_client,
            mirrors,
            downloader,
            instance_locks: InstanceLockManager,
            install_registry: InstallRegistry::default(),
            process_manager,
            meta_cache: meta_cache::MetaCache::default(),
            persistent: None,
        }
    }

    /// 使用默认配置构造非持久化 `AppCore`（正式运行请调用 [`AppCore::open`]）。
    pub fn with_defaults() -> Self {
        Self::new(AppConfig::default())
    }
}

pub(super) fn build_auth_client_factory(state: LiveAuthNetworkState) -> AuthClientBuilderFactory {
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
