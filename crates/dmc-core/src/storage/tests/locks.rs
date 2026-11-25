//! Application and instance lock contention tests.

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
