//! 跨进程单写者文件锁（`AppLock`）与进程内实例/副本三域并发协调器（`InstanceLockManager`）。
//!
//! - `AppLock` 绑定 `<AppDir>/run/app.lock` 文件描述符生命周期，防止多进程并发迁移数据库或双写配置；
//! - `InstanceLockManager` 结合 `active_runs` 表实现「正式实例写/启」、「单副本试跑」与「L3 整实例删除」三域互斥（INV-06）。
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, Weak};

use fs2::FileExt;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use super::{paths, AppDb};
use crate::error::{DmcError, DmcResult};

/// 跨进程单写者排他文件锁（`<AppDir>/run/app.lock`），析构关闭文件句柄时由操作系统自动释放。
#[derive(Debug)]
pub struct AppLock {
    _file: File,
}

impl AppLock {
    /// 非阻塞获取 `<AppDir>/run/app.lock` 排他锁；严禁 `unlink` 锁文件以免破坏 inode 互斥。
    pub fn acquire(app_dir: impl AsRef<Path>) -> DmcResult<Self> {
        let app = app_dir.as_ref();
        paths::ensure_tree(app, &["run"])?;
        let path = app.join("run/app.lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(paths::NOFOLLOW);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x00200000).share_mode(3);
        }
        let file = options.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || paths::is_link(&metadata) {
            return Err(DmcError::sandbox_violation("Invalid app lock file"));
        }
        FileExt::try_lock_exclusive(&file).map_err(|err| {
            if err.kind() == io::ErrorKind::WouldBlock
                || err.raw_os_error() == fs2::lock_contended_error().raw_os_error()
            {
                DmcError::instance_busy("Another process holds the app lock")
            } else {
                err.into()
            }
        })?;
        Ok(Self { _file: file })
    }
}

type LockTable = HashMap<String, Weak<AsyncMutex<()>>>;
static LOCKS: LazyLock<Mutex<LockTable>> = LazyLock::new(Mutex::default);

/// Owns the local guard and the advisory file lock for the entire operation.
#[derive(Debug)]
pub struct InstanceGuard {
    _shared: Option<File>,
    _local: OwnedMutexGuard<()>,
}

impl InstanceGuard {
    fn bind(local: OwnedMutexGuard<()>, id: &str, db: &AppDb) -> DmcResult<Self> {
        Ok(Self {
            _shared: db
                .leases
                .as_ref()
                .map(|leases| leases.lock(id))
                .transpose()?,
            _local: local,
        })
    }

    pub(crate) fn local(local: OwnedMutexGuard<()>) -> Self {
        Self {
            _shared: None,
            _local: local,
        }
    }
}

/// 进程内按实例/副本维度分桶的异步互斥锁协调器（弱引用自动回收空闲锁槽，无内存泄漏）。
#[derive(Debug, Default, Clone, Copy)]
pub struct InstanceLockManager;

impl InstanceLockManager {
    /// 按大小写不敏感的 `instance_id` 获取正式实例协程互斥锁（用于多开启动与状态同步）。
    pub async fn acquire(&self, instance_id: &str) -> DmcResult<OwnedMutexGuard<()>> {
        validate_id(instance_id)?;
        acquire_lock_key(instance_id.to_ascii_lowercase()).await
    }

    /// Hold the process and DataRoot locks without checking running JVMs (multi-launch).
    pub(crate) async fn acquire_scoped(&self, id: &str, db: &AppDb) -> DmcResult<InstanceGuard> {
        InstanceGuard::bind(self.acquire(id).await?, id, db)
    }

    /// Skip startup maintenance while another process or task holds the instance lock.
    pub(crate) fn try_acquire(&self, id: &str, db: &AppDb) -> DmcResult<Option<InstanceGuard>> {
        validate_id(id)?;
        let Ok(local) = mutex_for(id.to_ascii_lowercase())?.try_lock_owned() else {
            return Ok(None);
        };
        match InstanceGuard::bind(local, id, db) {
            Ok(guard) => Ok(Some(guard)),
            Err(error) if error.code == crate::ErrorCode::InstanceBusy => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// 获取正式实例写锁，并核验该正式实例无存活或未核实 `STARTING` 进程（运行中的隔离副本 `is_clone = 1` 不阻塞正式实例）。
    pub async fn acquire_for_write(
        &self,
        instance_id: &str,
        db: &AppDb,
    ) -> DmcResult<InstanceGuard> {
        let guard = self.acquire_scoped(instance_id, db).await?;
        db.require_shared_idle(instance_id, false)?;
        let active = db.list_active_for_instance(instance_id)?;
        if active.is_empty() {
            return Ok(guard);
        }
        // 若存在历史遗留记录，先向内核核实进程是否已退出，避免僵尸记录永久锁死实例。
        db.reconcile(active)?;
        if !db.list_active_for_instance(instance_id)?.is_empty() {
            return Err(DmcError::instance_busy(
                "Instance has an active or unverified game process",
            ));
        }
        Ok(guard)
    }

    /// 获取隔离副本进程内协程互斥锁（锁键 `clone:<clone_id>`），不拦截活跃副本试跑进程。
    ///
    /// 供纯只读副本查询与 `diff_instance_clone` 使用：仍与副本写/删操作串行，但不再被运行中的试跑 JVM 阻断。
    pub async fn acquire_clone_mutex(&self, clone_id: &str) -> DmcResult<OwnedMutexGuard<()>> {
        validate_id(clone_id)?;
        // `validate_id` 禁止正式 ID 含冒号，`clone:` 前缀天然与所有正式实例锁键零冲突。
        acquire_lock_key(format!("clone:{}", clone_id.to_ascii_lowercase())).await
    }

    /// 获取隔离副本专属写锁（锁键 `clone:<clone_id>` 与正式实例完全隔离），拦截同一副本并发双开或运行中改写。
    pub async fn acquire_for_clone(
        &self,
        clone_id: &str,
        db: &AppDb,
    ) -> DmcResult<OwnedMutexGuard<()>> {
        let guard = self.acquire_clone_mutex(clone_id).await?;
        let active = db.list_active_for_clone(clone_id)?;
        if active.is_empty() {
            return Ok(guard);
        }
        db.reconcile(active)?;
        if !db.list_active_for_clone(clone_id)?.is_empty() {
            return Err(DmcError::instance_busy(
                "Clone has an active or unverified game process",
            ));
        }
        Ok(guard)
    }

    /// 获取正式实例 L3 删除锁：只要正式实例自身或任一关联隔离副本仍在运行，即返回 `INSTANCE_BUSY` 防止留下孤儿副本进程。
    pub async fn acquire_for_delete(
        &self,
        instance_id: &str,
        db: &AppDb,
    ) -> DmcResult<InstanceGuard> {
        let guard = self.acquire_scoped(instance_id, db).await?;
        db.require_shared_idle(instance_id, true)?;
        let active = db.list_active_for_instance_including_clones(instance_id)?;
        if active.is_empty() {
            return Ok(guard);
        }
        db.reconcile(active)?;
        if !db
            .list_active_for_instance_including_clones(instance_id)?
            .is_empty()
        {
            return Err(DmcError::instance_busy(
                "Instance or an associated clone has an active or unverified game process",
            ));
        }
        Ok(guard)
    }
}

async fn acquire_lock_key(key: String) -> DmcResult<OwnedMutexGuard<()>> {
    Ok(mutex_for(key)?.lock_owned().await)
}

fn mutex_for(key: String) -> DmcResult<Arc<AsyncMutex<()>>> {
    let mut locks = LOCKS
        .lock()
        .map_err(|_| DmcError::internal("Instance lock registry poisoned"))?;
    locks.retain(|_, m| m.strong_count() > 0);
    let slot = locks.entry(key).or_default();
    let mutex = slot.upgrade().unwrap_or_else(|| {
        let mutex = Arc::new(AsyncMutex::new(()));
        *slot = Arc::downgrade(&mutex);
        mutex
    });
    Ok(mutex)
}

fn is_windows_device_stem(id: &str) -> bool {
    let stem = id.split('.').next().unwrap_or_default();
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "NUL" | "AUX" | "PRN"
    ) || (stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit()
        && (stem.as_bytes()[..3].eq_ignore_ascii_case(b"COM")
            || stem.as_bytes()[..3].eq_ignore_ascii_case(b"LPT")))
}

/// 校验实例或副本 ID 是否为合法跨平台单段目录名（拒绝空串、首尾点号、路径分隔符及 Windows `CON`/`NUL`/`COM1` 等保留设备名）。
pub fn validate_id(id: &str) -> DmcResult<()> {
    if id.is_empty()
        || id.starts_with('.')
        || id.ends_with('.')
        || is_windows_device_stem(id)
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(DmcError::invalid_params("Invalid instance id"));
    }
    Ok(())
}

/// 校验 Minecraft 或模组加载器版本号段（允许 `[A-Za-z0-9._+-]`，兼容 Quilt/Fabric 含 `+` 构建元数据，
/// 仍严格拒绝空串、首尾 `.`、`..`、路径分隔符与 Windows 保留设备名）。
pub fn validate_version_segment(version: &str) -> DmcResult<()> {
    if version.is_empty()
        || version.starts_with('.')
        || version.ends_with('.')
        || version.contains("..")
        || is_windows_device_stem(version)
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
    {
        return Err(DmcError::invalid_params("Invalid version segment"));
    }
    Ok(())
}

/// 按单个实例维度跟踪在途安装/导入状态的轻量协调器（跨实例完全隔离，互不阻塞）。
#[derive(Debug, Default, Clone)]
pub struct InstallRegistry {
    active: Arc<Mutex<HashMap<String, String>>>,
}

/// 单个实例正在安装/导入期间持有的 RAII 守卫，离开作用域或取消/报错时自动释放。
#[derive(Debug)]
pub struct InstanceInstallGuard {
    active: Arc<Mutex<HashMap<String, String>>>,
    key: String,
}

impl Drop for InstanceInstallGuard {
    fn drop(&mut self) {
        let mut set = self.active.lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.key);
    }
}

impl InstallRegistry {
    /// 标记指定实例进入安装态；同一实例并发重复安装直接返回 `INSTANCE_BUSY`，其他实例不受影响。
    pub fn begin(&self, instance_id: &str) -> DmcResult<InstanceInstallGuard> {
        validate_id(instance_id)?;
        let key = instance_id.to_ascii_lowercase();
        let mut set = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if set.contains_key(&key) {
            return Err(DmcError::instance_busy("该版本正在安装中，请勿重复操作。"));
        }
        set.insert(key.clone(), instance_id.to_owned());
        Ok(InstanceInstallGuard {
            active: Arc::clone(&self.active),
            key,
        })
    }

    /// Snapshot instance identities under the same mutex used for guard registration and removal.
    pub fn active_instances(&self) -> Vec<String> {
        let mut ids: Vec<_> = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        ids.sort();
        ids
    }

    /// 检查指定实例当前是否正在安装或导入。
    pub fn is_installing(&self, instance_id: &str) -> bool {
        let key = instance_id.to_ascii_lowercase();
        let set = self.active.lock().unwrap_or_else(|e| e.into_inner());
        set.contains_key(&key)
    }
}

#[cfg(test)]
#[path = "tests/locks.rs"]
mod tests;
