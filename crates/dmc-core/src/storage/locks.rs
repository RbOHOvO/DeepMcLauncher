//! Keep the app lock for the writer's lifetime. Startup, recovery and edits share the same
//! process-wide instance mutex; keep its guard through the final durable write/spawn registration.
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, Weak};

use fs2::FileExt;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use super::{paths, AppDb};
use crate::error::{DmcError, DmcResult};

#[derive(Debug)]
pub struct AppLock {
    _file: File,
}

impl AppLock {
    /// Nonblocking. Closing the descriptor releases the lock; never unlink the lock file.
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

#[derive(Debug, Default, Clone, Copy)]
pub struct InstanceLockManager;

impl InstanceLockManager {
    pub async fn acquire(&self, instance_id: &str) -> DmcResult<OwnedMutexGuard<()>> {
        validate_id(instance_id)?;
        acquire_lock_key(instance_id.to_ascii_lowercase()).await
    }

    pub async fn acquire_for_write(
        &self,
        instance_id: &str,
        db: &AppDb,
    ) -> DmcResult<OwnedMutexGuard<()>> {
        let guard = self.acquire(instance_id).await?;
        let active = db.list_active_for_instance(instance_id)?;
        if active.is_empty() {
            return Ok(guard);
        }
        db.reconcile(active)?;
        if !db.list_active_for_instance(instance_id)?.is_empty() {
            return Err(DmcError::instance_busy(
                "Instance has an active or unverified game process",
            ));
        }
        Ok(guard)
    }

    /// Acquires the per-clone mutex (`clone:<clone_id>`) and verifies no live/unverified run exists
    /// for `clone_id`, preventing concurrent double-launch of the same isolated clone while keeping
    /// the parent formal instance unlocked.
    pub async fn acquire_for_clone(
        &self,
        clone_id: &str,
        db: &AppDb,
    ) -> DmcResult<OwnedMutexGuard<()>> {
        validate_id(clone_id)?;
        let guard = acquire_lock_key(format!("clone:{}", clone_id.to_ascii_lowercase())).await?;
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

    /// Acquires the formal instance mutex and blocks L3 deletion if either the formal instance
    /// or any associated isolated clone has an active/unverified game process.
    pub async fn acquire_for_delete(
        &self,
        instance_id: &str,
        db: &AppDb,
    ) -> DmcResult<OwnedMutexGuard<()>> {
        let guard = self.acquire(instance_id).await?;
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
    let mutex = {
        let mut locks = LOCKS
            .lock()
            .map_err(|_| DmcError::internal("Instance lock registry poisoned"))?;
        locks.retain(|_, m| m.strong_count() > 0);
        let slot = locks.entry(key).or_default();
        match slot.upgrade() {
            Some(m) => m,
            None => {
                let m = Arc::new(AsyncMutex::new(()));
                *slot = Arc::downgrade(&m);
                m
            }
        }
    };
    Ok(mutex.lock_owned().await)
}

/// IDs are single portable path components. Names for display live in `InstanceConfig::name`.
pub fn validate_id(id: &str) -> DmcResult<()> {
    let stem = id.split('.').next().unwrap_or_default();
    let is_device = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "NUL" | "AUX" | "PRN"
    ) || (stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit()
        && (stem.as_bytes()[..3].eq_ignore_ascii_case(b"COM")
            || stem.as_bytes()[..3].eq_ignore_ascii_case(b"LPT")));
    if id.is_empty()
        || id.starts_with('.')
        || id.ends_with('.')
        || is_device
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(DmcError::invalid_params("Invalid instance id"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/locks.rs"]
mod tests;
