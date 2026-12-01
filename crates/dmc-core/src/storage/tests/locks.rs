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

#[tokio::test]
async fn independent_appdirs_share_os_write_locks_and_active_game_leases() {
    use crate::storage::FsPaths;
    use crate::{AppCore, GameSpec, InstanceConfig, LoaderKind};
    const CHILD_ROOT: &str = "DMC_TEST_SHARED_INSTANCE_LOCK_ROOT";
    let id = "shared-run-lease-test";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let root = std::path::PathBuf::from(root);
        let child = AppCore::open(FsPaths::from_roots(
            root.join("child-app"),
            root.join("data"),
        ))
        .unwrap();
        assert_eq!(
            child.create_instance_snapshot(id).await.unwrap_err().code,
            ErrorCode::InstanceBusy
        );
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let open = |name| AppCore::open(FsPaths::from_roots(temp.path().join(name), &data)).unwrap();
    let a = open("a");
    let b = open("b");
    let check_child = || {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "storage::locks::tests::independent_appdirs_share_os_write_locks_and_active_game_leases"])
            .env(CHILD_ROOT, temp.path())
            .output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
    };
    let cfg = InstanceConfig::new(
        id,
        "Shared",
        "today",
        GameSpec {
            mc_version: "1.21".into(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
        },
    );
    a.create_instance(&cfg).await.unwrap();
    let lock_file = File::open(data.join(format!(".dmc-locks/instances/{id}.lock"))).unwrap();
    let a_guard = a
        .instance_locks()
        .acquire_for_write(id, a.db().unwrap())
        .await
        .unwrap();
    assert!(FileExt::try_lock_exclusive(&lock_file).is_err());
    {
        let mut write = Box::pin(b.create_instance_snapshot(id));
        assert!(futures_util::poll!(&mut write).is_pending());
    }
    check_child();
    drop(a_guard);
    FileExt::try_lock_exclusive(&lock_file).unwrap();
    assert_eq!(
        b.create_instance_snapshot(id).await.unwrap_err().code,
        ErrorCode::InstanceBusy
    );
    drop(lock_file);

    let db = a.db().unwrap();
    db.insert_run_starting("game", id, None).unwrap();
    let path = data.join(format!(".dmc-locks/runs/{id}/game.lease"));
    assert!(path.is_file());
    assert_eq!(
        b.create_instance_snapshot(id).await.unwrap_err().code,
        ErrorCode::InstanceBusy
    );
    let pid = std::process::id();
    let birth = crate::mc::query_proc_start_time_ns(pid).unwrap();
    db.mark_run_running("game", pid, birth).unwrap();
    let lease: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(lease["pid"], pid);
    assert_eq!(lease["proc_start_time_ns"], birth);
    assert!(lease["app_id"].is_string());
    assert_eq!(
        b.create_instance_snapshot(id).await.unwrap_err().code,
        ErrorCode::InstanceBusy
    );
    check_child();
    db.mark_run_exited("game").unwrap();
    assert!(!path.exists());
    b.create_instance_snapshot(id).await.unwrap();
    db.insert_run_starting("reused", id, None).unwrap();
    db.mark_run_running("reused", pid, birth - 2_000_000_000)
        .unwrap();
    // A disappeared or reused process no longer blocks another AppDir.
    b.create_instance_snapshot(id).await.unwrap();
    assert!(!path.with_file_name("reused.lease").exists());
}
