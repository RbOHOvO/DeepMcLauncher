//! Database migration, cache and process reconciliation tests.

use super::*;
use std::sync::{Arc, Barrier};
use tempfile::tempdir;

#[test]
fn migration_creates_all_tables_pragmas_and_search_triggers() -> DmcResult<()> {
    let root = tempdir()?;
    let path = root.path().join("app.db");
    let db = AppDb::open(&path)?;
    let conn = db.conn()?;
    let tables = conn
        .prepare(
            "SELECT name FROM pragma_table_list WHERE schema = 'main' AND name NOT LIKE 'sqlite_%'
         AND type IN ('table','virtual') ORDER BY name",
        )?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        tables,
        [
            "active_runs",
            "cache_kv",
            "trash_entries",
            "zh_mod_fts",
            "zh_mod_index"
        ]
    );
    let settings = conn.query_row(
        "SELECT (SELECT * FROM pragma_journal_mode), (SELECT * FROM pragma_synchronous),
         (SELECT * FROM pragma_foreign_keys), (SELECT * FROM pragma_busy_timeout),
         (SELECT * FROM pragma_user_version), (SELECT * FROM pragma_temp_store),
         (SELECT * FROM pragma_cache_size)",
        [],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i32>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, i32>(3)?,
                r.get::<_, i32>(4)?,
                r.get::<_, i32>(5)?,
                r.get::<_, i32>(6)?,
            ))
        },
    )?;
    assert_eq!(settings, ("wal".into(), 2, true, 5000, 3, 2, -16384));
    let search = |term| {
        conn.query_row(
            "SELECT count(*) FROM zh_mod_fts WHERE zh_mod_fts MATCH ?1",
            [term],
            |r| r.get::<_, i32>(0),
        )
    };
    conn.execute("INSERT INTO zh_mod_index(zh_name, en_name, updated_at) VALUES('机械动力', 'Create', 'today')", [])?;
    assert_eq!(search("械动力")?, 1);
    conn.execute("UPDATE zh_mod_index SET zh_name = '工业时代'", [])?;
    assert_eq!(search("械动力")?, 0);
    assert_eq!(search("业时代")?, 1);
    conn.execute("DELETE FROM zh_mod_index", [])?;
    assert_eq!(search("业时代")?, 0);
    drop(conn);
    drop(db);
    let newer = Connection::open(&path)?;
    newer.pragma_update(None, "user_version", 4)?;
    drop(newer);
    assert!(AppDb::open(&path).is_err());
    Ok(())
}

#[test]
fn migration_v1_to_v2_adds_exit_outcome_columns_and_persists_them() -> DmcResult<()> {
    let root = tempdir()?;
    let path = root.path().join("legacy_v1.db");
    {
        let conn = Connection::open(&path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE active_runs (
                 run_id TEXT PRIMARY KEY,
                 instance_id TEXT NOT NULL COLLATE NOCASE,
                 is_clone INTEGER NOT NULL DEFAULT 0 CHECK (is_clone IN (0, 1)),
                 clone_id TEXT,
                 state TEXT NOT NULL CHECK (state IN ('STARTING', 'RUNNING', 'EXITED')),
                 pid INTEGER,
                 proc_start_time_ns INTEGER,
                 started_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE TABLE trash_entries(id TEXT PRIMARY KEY, sha256 TEXT, blob_filename TEXT);
             CREATE TABLE cache_kv (key TEXT PRIMARY KEY, value TEXT NOT NULL, expires_at INTEGER);
             INSERT INTO active_runs (run_id, instance_id, is_clone, clone_id, state, pid, started_at, updated_at)
             VALUES ('legacy_run', 'inst_1', 1, 'clone_a', 'EXITED', 99, 100, 100);
             PRAGMA user_version = 1;",
        )?;
    }

    let db = AppDb::open(&path)?;
    let legacy = db.get_run("legacy_run")?.expect("legacy run exists");
    assert_eq!(legacy.exit_code, None);
    assert!(!legacy.stopped_by_user);

    db.insert_run_starting("crashed_run", "inst_1", Some("clone_a"))?;
    db.record_run_starting_pid("crashed_run", 101)?;
    db.mark_run_exited_with_outcome("crashed_run", Some(1), false)?;
    let crashed = db.get_run("crashed_run")?.expect("crashed run exists");
    assert_eq!(crashed.exit_code, Some(1));
    assert!(!crashed.stopped_by_user);

    db.insert_run_starting("stopped_run", "inst_1", Some("clone_a"))?;
    db.record_run_starting_pid("stopped_run", 102)?;
    db.mark_run_exited_with_outcome("stopped_run", None, true)?;
    let stopped = db.get_run("stopped_run")?.expect("stopped run exists");
    assert_eq!(stopped.exit_code, None);
    assert!(stopped.stopped_by_user);
    assert_eq!(
        db.latest_clone_run_id("clone_a")?.as_deref(),
        Some("stopped_run")
    );
    Ok(())
}

#[test]
fn cache_expires_and_only_one_connection_can_spend_a_token() -> DmcResult<()> {
    let root = tempdir()?;
    let path = root.path().join("app.db");
    let first = AppDb::open(&path)?;
    first.set_with_ttl("manifest:mc", "old", Some(0))?;
    assert_eq!(first.get("manifest:mc")?, None);
    first.set_with_ttl("manifest:mc", "updated", None)?;
    assert_eq!(first.get("manifest:mc")?.as_deref(), Some("updated"));
    first.set_with_ttl("confirm:expired", "opaque payload", Some(0))?;
    assert_eq!(first.consume_once("confirm:expired")?, None);
    assert_eq!(first.cleanup_expired()?, 0);
    first.set_with_ttl("old", "v", Some(0))?;
    assert_eq!(first.cleanup_expired()?, 1);
    first.set_with_ttl("old", "v", Some(0))?;
    let second = AppDb::open(&path)?;
    assert_eq!(first.cleanup_expired()?, 0);
    assert_eq!(second.get("manifest:mc")?.as_deref(), Some("updated"));
    first.set_with_ttl("confirm:token", "bound parameters", Some(300))?;
    let barrier = Arc::new(Barrier::new(2));
    let attempts = [first, second].map(|db| {
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            barrier.wait();
            db.consume_once("confirm:token").unwrap()
        })
    });
    let values = attempts.map(|t| t.join().unwrap());
    assert_eq!(
        values.iter().flatten().collect::<Vec<_>>(),
        [&"bound parameters"]
    );
    Ok(())
}

#[test]
fn reconciliation_distinguishes_live_reused_and_unverifiable_identities() -> DmcResult<()> {
    let root = tempdir()?;
    let db = AppDb::open(root.path().join("app.db"))?;
    for (id, pid) in [("live", 11), ("reused", 12), ("inaccessible", 13)] {
        db.insert_run_starting(id, id, None)?;
        db.mark_run_running(id, pid, 100_000_000_000)?;
    }
    db.reconcile_observations(db.list_non_exited_runs()?, |pid| match pid {
        11 => ProcessIdentity::Started(100_000_000_000),
        12 => ProcessIdentity::Started(105_000_000_000),
        13 => ProcessIdentity::Unknown,
        _ => unreachable!(),
    })?;
    assert_eq!(
        db.list_active_for_instance("live")?[0].state,
        RunState::Running
    );
    assert!(db.list_active_for_instance("reused")?.is_empty());
    assert_eq!(
        db.list_active_for_instance("inaccessible")?[0].state,
        RunState::Running
    );
    Ok(())
}

#[test]
fn restart_preserves_starting_and_retires_a_dead_process() -> DmcResult<()> {
    let root = tempdir()?;
    let path = root.path().join("app.db");
    let db = AppDb::open(&path)?;
    db.insert_run_starting("opening", "Instance", None)?;
    db.insert_run_starting("failed", "Instance", None)?;
    db.mark_run_exited("failed")?;
    assert!(db.mark_run_running("failed", 1, 1_000_000_000).is_err());
    db.insert_run_starting("detached", "Other", Some("clone"))?;
    #[cfg(unix)]
    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()?;
    #[cfg(windows)]
    let mut child = std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "exit 0"])
        .spawn()?;
    let pid = child.id();
    child.wait()?;
    db.mark_run_running("detached", pid, 1_000_000_000)?;
    assert!(db.list_active_for_instance("other")?.is_empty());
    assert_eq!(
        db.list_active_for_instance_including_clones("other")?[0]
            .clone_id
            .as_deref(),
        Some("clone")
    );
    assert_eq!(db.list_active_for_clone("clone")?[0].run_id, "detached");
    drop(db);
    let reopened = AppDb::open(&path)?;
    let remaining = reopened.list_non_exited_runs()?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].run_id, "opening");
    assert_eq!(remaining[0].state, RunState::Starting);
    assert_eq!(remaining, reopened.list_active_for_instance("instance")?);
    let exited: String = reopened.conn()?.query_row(
        "SELECT state FROM active_runs WHERE run_id = 'detached'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(exited, "EXITED");
    Ok(())
}

#[test]
fn unverified_starting_pid_stays_busy_until_exited_and_get_run_queries_by_id() -> DmcResult<()> {
    let root = tempdir()?;
    let db = AppDb::open(root.path().join("app.db"))?;
    db.insert_run_starting("run_unknown_birth", "inst_1", None)?;
    db.record_run_starting_pid("run_unknown_birth", 4242)?;

    let row = db.get_run("run_unknown_birth")?.expect("run exists");
    assert_eq!(row.state, RunState::Starting);
    assert_eq!(row.pid, Some(4242));
    assert_eq!(row.proc_start_time_ns, None);

    db.reconcile_observations(db.list_non_exited_runs()?, |_| ProcessIdentity::Unknown)?;
    db.reconcile_observations(db.list_non_exited_runs()?, |_| {
        ProcessIdentity::Started(123)
    })?;
    let still_starting = db.get_run("run_unknown_birth")?.expect("run exists");
    assert_eq!(still_starting.state, RunState::Starting);

    // A later PID attachment must survive a stale Gone observation.
    let previous = db.list_non_exited_runs()?;
    db.record_run_starting_pid("run_unknown_birth", 4243)?;
    db.reconcile_observations(previous, |_| ProcessIdentity::Gone)?;
    assert_eq!(db.list_non_exited_runs()?.len(), 1);
    db.reconcile_observations(db.list_non_exited_runs()?, |_| ProcessIdentity::Gone)?;
    db.insert_run_starting("legacy_running", "inst_1", None)?;
    db.record_run_starting_pid("legacy_running", 4244)?;
    db.conn()?.execute(
        "UPDATE active_runs SET state='RUNNING' WHERE run_id='legacy_running'",
        [],
    )?;
    db.reconcile_observations(db.list_non_exited_runs()?, |_| ProcessIdentity::Unknown)?;
    assert_eq!(
        db.get_run("legacy_running")?.unwrap().state,
        RunState::Running
    );
    db.reconcile_observations(db.list_non_exited_runs()?, |_| ProcessIdentity::Gone)?;
    assert!(db.list_active_for_instance("inst_1")?.is_empty());
    let finished = db.get_run("run_unknown_birth")?.expect("run exists");
    assert_eq!(finished.state, RunState::Exited);
    assert!(db.get_run("missing_run")?.is_none());
    Ok(())
}

#[cfg(unix)]
#[test]
fn detached_stop_rejects_subsecond_mismatch_without_signaling() {
    use crate::mc::launcher::process_identity::query_proc_start_time_ns;
    use std::process::Command;
    use std::time::Duration;

    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("app.db")).unwrap();
    let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let start = query_proc_start_time_ns(child.id()).unwrap();
    let near = if start % 1_000_000_000 == 999_000_000 {
        start - 1_000_000
    } else {
        start + 1_000_000
    };
    db.insert_run_starting("wrong-time", "inst", None).unwrap();
    db.mark_run_running("wrong-time", child.id(), near).unwrap();
    let result = db.stop_detached_run("wrong-time", Duration::ZERO);
    let alive = child.try_wait().unwrap().is_none();
    if alive {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert!(result.is_err());
    assert!(alive, "subsecond mismatch signaled the wrong process");
}

#[cfg(unix)]
#[test]
fn detached_stop_requires_an_identity_bound_signal_handle() {
    use crate::mc::launcher::process_identity::query_proc_start_time_ns;
    use std::process::Command;
    use std::time::Duration;

    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("app.db")).unwrap();
    let (mut child, start) = loop {
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let start = query_proc_start_time_ns(child.id()).unwrap();
        if start % 1_000_000_000 != 0 {
            break (child, start);
        }
        child.kill().unwrap();
        child.wait().unwrap();
        std::thread::sleep(Duration::from_millis(10));
    };
    db.insert_run_starting("detached-stop", "inst", None)
        .unwrap();
    db.mark_run_running("detached-stop", child.id(), start)
        .unwrap();
    let result = db.stop_detached_run("detached-stop", Duration::from_secs(1));
    #[cfg(not(target_os = "linux"))]
    assert!(result.is_err());
    if let Err(error) = result {
        let alive = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        child.wait().unwrap();
        assert!(alive);
        assert_eq!(error.code, crate::ErrorCode::Conflict);
        assert_eq!(
            db.get_run("detached-stop").unwrap().unwrap().state,
            RunState::Running
        );
        return;
    }
    child.wait().unwrap();
    let run = db.get_run("detached-stop").unwrap().unwrap();
    assert_eq!(run.state, RunState::Exited);
    assert!(run.stopped_by_user);
}

#[test]
fn open_run_query_uses_partial_index_after_existing_db_upgrade() -> DmcResult<()> {
    let temp = tempdir()?;
    let path = temp.path().join("v2.db");
    let db = AppDb::open(&path)?;
    db.insert_run_starting("old", "formal", None)?;
    db.mark_run_exited("old")?;
    db.insert_run_starting("live", "formal", None)?;
    // 模拟升级前已经是 v2 且有数据的数据库。
    db.conn()?
        .execute_batch("DROP INDEX idx_active_runs_open")?;
    drop(db);
    for _ in 0..2 {
        let db = AppDb::open(&path)?;
        let conn = db.conn()?;
        let mut explain = conn.prepare(
            "EXPLAIN QUERY PLAN SELECT * FROM active_runs WHERE state != 'EXITED'
             ORDER BY started_at, run_id",
        )?;
        let details = explain
            .query_map([], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(
            details
                .iter()
                .any(|step| step.contains("idx_active_runs_open")),
            "{details:?}"
        );
        assert!(!details.iter().any(|step| step.contains("TEMP B-TREE")));
        drop(explain);
        drop(conn);
        assert_eq!(db.list_non_exited_runs()?[0].run_id, "live");
    }
    Ok(())
}

#[test]
fn lease_recovery_removes_only_owners_uncommitted_or_exited_runs_in_original_root() -> DmcResult<()>
{
    use crate::storage::FsPaths;
    let temp = tempdir()?;
    let paths = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    paths.ensure_app_dirs()?;
    let owner = AppDb::open_for_paths(&paths)?;
    for run in ["uncommitted", "exited", "unknown"] {
        owner.insert_run_starting(run, "inst", None)?;
    }
    // Model both sides of the filesystem/SQLite crash boundary.
    owner
        .conn()?
        .execute("DELETE FROM active_runs WHERE run_id = 'uncommitted'", [])?;
    owner.conn()?.execute(
        "UPDATE active_runs SET state = 'EXITED' WHERE run_id = 'exited'",
        [],
    )?;
    drop(owner);

    let directory = paths.data_root.join(".dmc-locks/runs/inst");
    let foreign = FsPaths::from_roots(temp.path().join("foreign"), &paths.data_root);
    foreign.ensure_app_dirs()?;
    let other_app = AppDb::open_for_paths(&foreign)?;
    assert!(directory.join("uncommitted.lease").is_file());
    assert!(directory.join("exited.lease").is_file());

    let elsewhere = FsPaths::from_roots(&paths.app_dir, temp.path().join("other-data"));
    drop(AppDb::open_for_paths(&elsewhere)?);
    assert!(!elsewhere
        .data_root
        .join(".dmc-locks/runs/inst/unknown.lease")
        .exists());
    assert!(directory.join("unknown.lease").is_file());
    let owner = AppDb::open_for_paths(&paths)?;
    assert!(!directory.join("uncommitted.lease").exists());
    assert!(!directory.join("exited.lease").exists());
    assert!(directory.join("unknown.lease").is_file());
    assert_eq!(
        other_app
            .require_shared_idle("inst", false)
            .unwrap_err()
            .code,
        crate::ErrorCode::InstanceBusy
    );
    owner.mark_run_exited("unknown")?;
    other_app.require_shared_idle("inst", false)
}
