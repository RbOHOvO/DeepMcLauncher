//! 应用总装门面（`AppCore`，严格零 AI 依赖，守住 INV-01）。
//!
//! 持有全局单写者锁 `AppLock`，统一装配存储、凭据加密与脱敏、网络下载、三类认证、Java 匹配及游戏启动。
//!
//! 子模块导览：
//! - `adapters`：内部桥接适配器（`CredentialVault` → `AuthCredentialStore`、`AppDb` → `RunLifecycleHook`）；
//! - `instances`：串行 `config.toml` 提交流水线、防脑裂热重载与单实例写锁 CRUD；
//! - `accounts`：离线/微软/外置账号登记、`cred_key` 规范化同步与启动令牌解析；
//! - `java_tools`：元数据驱动 Java 探测匹配与 `authlib-injector.jar` 校验准备；
//! - `launch`：受信实例/副本目录解析、副本与正式实例分锁启动及带重对账的停机等待。

mod accounts;
mod accounts_ms;
mod adapters;
mod bootstrap;
mod clone_bisect;
mod clone_target;
mod instance_notes;
mod instances;
mod java_tools;
mod launch;
mod m2_bbsmc;
mod m2_cached;
mod m2_content;
mod m2_curseforge;
mod m2_local_import;
mod m2_storage;
mod m3_clones;
pub(crate) mod meta_cache;
mod preflight;

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, RwLock as StdRwLock};

use tokio::sync::{Mutex as AsyncMutex, RwLock};

use crate::auth::{AuthManager, KeyedRefreshLocks, MicrosoftAuthProvider, YggdrasilAuthProvider};
use crate::error::{DmcError, DmcResult};
use crate::events::EventBus;
use crate::mc::ProcessLauncher;
use crate::net::{MirrorRegistry, MultiSourceDownloader, NetClient, ProxyCredentials};
use crate::security::{CredentialVault, Redactor};
use crate::storage::{
    validate_id, AppDb, AppLock, ConfigStore, FsPaths, InstallRegistry, InstanceInstallGuard,
    InstanceLockManager, InstanceStore,
};
use crate::types::{AppConfig, NetworkSettings};

/// 凭据仓库与数据库运行生命周期的适配器。
pub use adapters::{DbRunLifecycleHook, VaultAuthCredentialStore};
/// Safe previews and mutation receipts for formal instance project notes.
pub use instance_notes::{InstanceNotesRead, MutationReceipt};
pub use java_tools::{
    AUTHLIB_INJECTOR_DOWNLOAD_URL, AUTHLIB_INJECTOR_SHA256, AUTHLIB_INJECTOR_VERSION,
};
/// 本地拖放/导入内容文件结果报告。
pub use m2_local_import::LocalImportReport;

/// 核心脱管游戏进程管理器别名。
pub type ProcessManager = ProcessLauncher;

/// 认证客户端共同使用的网络配置和代理凭据。
pub(super) type LiveAuthNetworkState = Arc<StdRwLock<(NetworkSettings, Option<ProxyCredentials>)>>;

/// 完整应用持有的持久化仓库与认证服务。
pub(super) struct PersistentState {
    /// 在持久化 `AppCore` 全生命周期内持有 `<AppDir>/run/app.lock`，阻止多进程并发写库。
    pub(super) _app_lock: AppLock,
    /// 应用目录与游戏数据根。
    pub(super) paths: FsPaths,
    /// 全局配置文件仓库。
    pub(super) config_store: ConfigStore,
    /// 本地状态数据库。
    pub(super) db: Arc<AppDb>,
    /// 正式实例配置仓库。
    pub(super) instance_store: InstanceStore,
    /// 加密凭据仓库。
    pub(super) vault: Arc<CredentialVault>,
    /// 认证凭据读写适配器。
    pub(super) auth_store: Arc<VaultAuthCredentialStore>,
    /// 多账号认证协调器。
    pub(super) auth_manager: Arc<AuthManager>,
    /// 微软登录提供方。
    pub(super) microsoft_auth: Arc<MicrosoftAuthProvider>,
    /// 外置登录提供方。
    pub(super) yggdrasil_auth: Arc<YggdrasilAuthProvider>,
    /// 认证客户端当前网络配置。
    pub(super) live_auth_network: LiveAuthNetworkState,
    /// 将运行生命周期写入数据库的回调。
    pub(super) run_hook: Arc<DbRunLifecycleHook>,
}

/// `dmc-core` 强类型核心门面（零 AI 依赖，守住 INV-01），供桌面端、CLI 与 `dmc-ai` 共用。
#[derive(Clone)]
pub struct AppCore {
    config: Arc<RwLock<AppConfig>>,
    config_commit_lock: Arc<AsyncMutex<()>>,
    cred_key_locks: KeyedRefreshLocks,
    events: EventBus,
    redactor: Arc<Redactor>,
    net_client: NetClient,
    mirrors: Arc<MirrorRegistry>,
    downloader: MultiSourceDownloader,
    instance_locks: InstanceLockManager,
    install_registry: InstallRegistry,
    process_manager: ProcessManager,
    meta_cache: meta_cache::MetaCache,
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
    /// 访问持久化服务，临时核心实例没有这些服务。
    pub(super) fn persistent(&self) -> DmcResult<&Arc<PersistentState>> {
        self.persistent.as_ref().ok_or_else(|| {
            DmcError::internal(
                "AppCore was initialized without persistent storage; call AppCore::open(paths)",
            )
        })
    }

    // ── 核心子服务只读访问器 ───────────────────────────────────────────────────

    /// 获取进程内高频事件广播总线。
    pub fn events(&self) -> &EventBus {
        &self.events
    }

    /// 获取 5 出口全局脱敏网关。
    pub fn redactor(&self) -> &Arc<Redactor> {
        &self.redactor
    }

    /// 获取支持热重建的底层 HTTP / 代理 / DoH 网络客户端。
    pub fn net_client(&self) -> &NetClient {
        &self.net_client
    }

    /// 获取下载镜像注册表（管理官方源与 BMCLAPI 独立取消令牌）。
    pub fn mirrors(&self) -> &Arc<MirrorRegistry> {
        &self.mirrors
    }

    /// 获取多源并发下载器（支持热切源与 100ms 进度聚合）。
    pub fn downloader(&self) -> &MultiSourceDownloader {
        &self.downloader
    }

    /// 获取受管脱管 Minecraft 进程管理器。
    pub fn process_manager(&self) -> &ProcessManager {
        &self.process_manager
    }

    /// 获取单实例/单副本异步锁管理器句柄。
    pub fn instance_locks(&self) -> InstanceLockManager {
        self.instance_locks
    }

    /// 标记指定实例进入在途安装态（仅拦截该实例启动，其他实例可正常游戏）。
    pub fn begin_instance_install(&self, instance_id: &str) -> DmcResult<InstanceInstallGuard> {
        self.install_registry.begin(instance_id)
    }

    /// List instances with an active install guard, including pre-download preparation.
    pub fn installing_instances(&self) -> Vec<String> {
        self.install_registry.active_instances()
    }

    /// 查询指定实例当前是否正在安装或导入。
    pub fn is_instance_installing(&self, instance_id: &str) -> bool {
        self.install_registry.is_installing(instance_id)
    }

    /// 获取进程内共享的公开元数据二级缓存与单飞合并器。
    pub(crate) fn meta_cache(&self) -> &meta_cache::MetaCache {
        &self.meta_cache
    }

    /// 可选获取持久化数据库引用（非持久化测试核心返回 `None`）。
    pub(crate) fn db_opt(&self) -> Option<&Arc<AppDb>> {
        self.persistent.as_ref().map(|p| &p.db)
    }

    /// 获取双根目录路径句柄（非持久化模式返回错误）。
    pub fn paths(&self) -> DmcResult<&FsPaths> {
        Ok(&self.persistent()?.paths)
    }

    /// 获取 WAL SQLite 数据库句柄（非持久化模式返回错误）。
    pub fn db(&self) -> DmcResult<&Arc<AppDb>> {
        Ok(&self.persistent()?.db)
    }

    /// 获取加密凭据箱 `CredentialVault`（非持久化模式返回错误）。
    pub fn vault(&self) -> DmcResult<&Arc<CredentialVault>> {
        Ok(&self.persistent()?.vault)
    }

    /// 获取三类登录统一调度器 `AuthManager`。
    pub fn auth_manager(&self) -> DmcResult<&Arc<AuthManager>> {
        Ok(&self.persistent()?.auth_manager)
    }

    /// 获取桥接凭据箱的认证凭据存储适配器。
    pub fn auth_store(&self) -> DmcResult<&Arc<VaultAuthCredentialStore>> {
        Ok(&self.persistent()?.auth_store)
    }

    /// 获取微软正版登录提供方。
    pub fn microsoft_auth(&self) -> DmcResult<&Arc<MicrosoftAuthProvider>> {
        Ok(&self.persistent()?.microsoft_auth)
    }

    /// 获取外置登录（Yggdrasil / `authlib-injector`）提供方。
    pub fn yggdrasil_auth(&self) -> DmcResult<&Arc<YggdrasilAuthProvider>> {
        Ok(&self.persistent()?.yggdrasil_auth)
    }

    /// 显式尝试抢占 `<AppDir>/run/app.lock`（注意 `AppCore::open` 启动时已默认持有该锁）。
    pub fn acquire_app_lock(&self) -> DmcResult<AppLock> {
        AppLock::acquire(&self.paths()?.app_dir)
    }

    /// 校验 `instance_id` 合法性后返回正式实例根目录 `<DataRoot>/instances/<instance_id>`。
    pub fn instance_dir(&self, instance_id: &str) -> DmcResult<PathBuf> {
        validate_id(instance_id)?;
        Ok(self.paths()?.instances_dir().join(instance_id))
    }
}
