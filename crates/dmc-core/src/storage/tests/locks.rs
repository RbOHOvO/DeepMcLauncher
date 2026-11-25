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
        assert!(InstanceLockManager
            .acquire_for_clone(
                invalid,
                &AppDb::open(tempfile::tempdir().unwrap().path().join("db")).unwrap()
            )
            .await
            .is_err());
    }
}

#[tokio::test]
async fn clone_runs_do_not_block_formal_writes_but_block_same_clone_and_parent_delete() {
    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("app.db")).unwrap();
    let mgr = InstanceLockManager;

    // Register an active unverified STARTING run on clone_alpha of inst_main.
    db.insert_run_starting("run_clone_alpha", "inst_main", Some("clone_alpha"))
        .unwrap();

    // 1. Running clone MUST NOT block formal instance `acquire_for_write`.
    let formal_guard = mgr.acquire_for_write("inst_main", &db).await.unwrap();
    drop(formal_guard);

    // 2. Same `clone_id` (`clone_alpha`, case-insensitive) MUST be rejected with INSTANCE_BUSY,
    //    whereas a sibling clone (`clone_beta`) succeeds independently.
    assert_eq!(
        mgr.acquire_for_clone("CLONE_ALPHA", &db)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    drop(mgr.acquire_for_clone("clone_beta", &db).await.unwrap());

    // 3. Parent L3 deletion (`acquire_for_delete`) MUST be rejected with INSTANCE_BUSY while clone runs.
    assert_eq!(
        mgr.acquire_for_delete("inst_main", &db)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );

    // Once clone exits, both `acquire_for_clone` and `acquire_for_delete` succeed cleanly.
    db.mark_run_exited("run_clone_alpha").unwrap();
    drop(mgr.acquire_for_clone("clone_alpha", &db).await.unwrap());
    drop(mgr.acquire_for_delete("inst_main", &db).await.unwrap());
}

#[tokio::test]
async fn clone_mutex_allows_read_during_active_run_and_version_segment_allows_plus() {
    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("app.db")).unwrap();
    db.insert_run_starting("run_clone_live", "inst_main", Some("clone_live"))
        .unwrap();

    // Read-only clone mutex does not reject active clone runs, but still serializes in-process.
    let guard = InstanceLockManager
        .acquire_clone_mutex("clone_live")
        .await
        .unwrap();
    let mut waiter = Box::pin(InstanceLockManager.acquire_clone_mutex("CLONE_LIVE"));
    assert!(futures_util::poll!(&mut waiter).is_pending());
    drop(guard);
    drop(waiter.await.unwrap());

    assert!(validate_version_segment("0.26.0+build.132").is_ok());
    assert!(validate_version_segment("10.13.4.1614-1.7.10").is_ok());
    for bad in [
        "",
        ".",
        "..",
        ".hidden",
        "1.20.",
        "1.20/../bad",
        "CON",
        "a/b",
    ] {
        assert!(validate_version_segment(bad).is_err(), "{bad}");
    }
}
