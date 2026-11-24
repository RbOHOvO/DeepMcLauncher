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
        let mutex = {
            let mut locks = LOCKS
                .lock()
                .map_err(|_| DmcError::internal("Instance lock registry poisoned"))?;
            locks.retain(|_, m| m.strong_count() > 0);
            let slot = locks.entry(instance_id.to_ascii_lowercase()).or_default();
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
}

/// IDs are single portable path components. Names for display live in InstanceConfig::name.
pub(super) fn validate_id(id: &str) -> DmcResult<()> {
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
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn app_lock_contends_and_releases_on_drop() {
        let app = tempfile::tempdir().unwrap();
        let first = AppLock::acquire(app.path()).unwrap();
        assert_eq!(
            AppLock::acquire(app.path()).unwrap_err().code,
            ErrorCode::InstanceBusy
        );
        drop(first);
        AppLock::acquire(app.path()).unwrap();
    }

    #[tokio::test]
    async fn unresolved_start_survives_reopen_and_blocks_write() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("app.db");
        let db = AppDb::open(&path).unwrap();
        db.insert_run_starting("run1", "inst1", None).unwrap();
        drop(db);
        let db = AppDb::open(&path).unwrap();
        let manager = InstanceLockManager;
        assert_eq!(
            manager
                .acquire_for_write("INST1", &db)
                .await
                .unwrap_err()
                .code,
            ErrorCode::InstanceBusy
        );
        db.mark_run_exited("run1").unwrap();
        drop(manager.acquire_for_write("inst1", &db).await.unwrap());
    }

    #[tokio::test]
    async fn write_gate_reconciles_a_process_that_exited_since_startup() {
        let temp = tempfile::tempdir().unwrap();
        let db = AppDb::open(temp.path().join("app.db")).unwrap();
        let pid = std::process::id();
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[Pid::from_u32(pid)]),
            true,
            ProcessRefreshKind::new(),
        );
        if let Some(proc) = system
            .process(Pid::from_u32(pid))
            .filter(|p| p.start_time() > 0)
        {
            db.insert_run_starting("live", "running", None).unwrap();
            db.mark_run_running("live", pid, (proc.start_time() as i64) * 1_000_000_000)
                .unwrap();
            assert_eq!(
                InstanceLockManager
                    .acquire_for_write("running", &db)
                    .await
                    .unwrap_err()
                    .code,
                ErrorCode::InstanceBusy
            );
        }
        #[cfg(unix)]
        let child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn();
        #[cfg(windows)]
        let child = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "exit 0"])
            .spawn();
        let mut child = child.unwrap();
        let pid = child.id();
        child.wait().unwrap();
        db.insert_run_starting("old", "ended", None).unwrap();
        db.mark_run_running("old", pid, 1_000_000_000).unwrap();
        drop(
            InstanceLockManager
                .acquire_for_write("ended", &db)
                .await
                .unwrap(),
        );
        assert!(db.list_active_for_instance("ended").unwrap().is_empty());
    }

    #[tokio::test]
    async fn independent_managers_serialize_the_same_id_only() {
        let guard = InstanceLockManager.acquire("inst_lock").await.unwrap();
        let mut waiter = Box::pin(InstanceLockManager.acquire("INST_LOCK"));
        assert!(futures_util::poll!(&mut waiter).is_pending());
        drop(InstanceLockManager.acquire("other_id").await.unwrap());
        drop(guard);
        drop(waiter.await.unwrap());
        for invalid in ["", "..", "../x", "NUL", "lpt2", "x:y"] {
            assert!(InstanceLockManager.acquire(invalid).await.is_err());
        }
    }
}
