//! Embedded SQLite state. Instance configuration lives exclusively in instance.toml.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

use crate::error::{DmcError, DmcResult};
use crate::types::{ActiveRunRecord, RunState};

const SCHEMA_V1: &str = "
CREATE TABLE zh_mod_index (
    rowid INTEGER PRIMARY KEY AUTOINCREMENT,
    modrinth_slug TEXT,
    curseforge_id INTEGER,
    mcmod_id INTEGER,
    en_name TEXT NOT NULL,
    zh_name TEXT NOT NULL,
    aliases TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_zh_mod_slug ON zh_mod_index(modrinth_slug);
CREATE INDEX idx_zh_mod_cf ON zh_mod_index(curseforge_id);
CREATE VIRTUAL TABLE zh_mod_fts USING fts5(
    zh_name, aliases, en_name,
    content='zh_mod_index', content_rowid='rowid', tokenize='trigram'
);
CREATE TRIGGER zh_mod_index_ai AFTER INSERT ON zh_mod_index BEGIN
    INSERT INTO zh_mod_fts(rowid, zh_name, aliases, en_name)
        VALUES (new.rowid, new.zh_name, new.aliases, new.en_name);
END;
CREATE TRIGGER zh_mod_index_ad AFTER DELETE ON zh_mod_index BEGIN
    INSERT INTO zh_mod_fts(zh_mod_fts, rowid, zh_name, aliases, en_name)
        VALUES ('delete', old.rowid, old.zh_name, old.aliases, old.en_name);
END;
CREATE TRIGGER zh_mod_index_au AFTER UPDATE ON zh_mod_index BEGIN
    INSERT INTO zh_mod_fts(zh_mod_fts, rowid, zh_name, aliases, en_name)
        VALUES ('delete', old.rowid, old.zh_name, old.aliases, old.en_name);
    INSERT INTO zh_mod_fts(rowid, zh_name, aliases, en_name)
        VALUES (new.rowid, new.zh_name, new.aliases, new.en_name);
END;
CREATE TABLE trash_entries (
    id TEXT PRIMARY KEY,
    blob_filename TEXT NOT NULL UNIQUE,
    sha256 TEXT NOT NULL,
    original_instance_id TEXT NOT NULL,
    original_rel_path TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    has_remote_source INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_trash_sha256 ON trash_entries(sha256);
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
CREATE INDEX idx_active_runs_inst ON active_runs(instance_id, state);
CREATE TABLE cache_kv (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    expires_at INTEGER
);
CREATE INDEX idx_cache_kv_exp ON cache_kv(expires_at);
";

#[derive(Debug)]
pub struct AppDb {
    connection: Mutex<Connection>,
}

impl AppDb {
    pub fn open(path: impl AsRef<Path>) -> DmcResult<Self> {
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let mode: String = connection.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        if mode != "wal" {
            return Err(DmcError::internal("SQLite could not enable WAL mode"));
        }
        connection.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;
        let migration = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = migration.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 => {
                migration.execute_batch(SCHEMA_V1)?;
                migration.pragma_update(None, "user_version", 1)?;
            }
            1 => {}
            _ => {
                return Err(DmcError::invalid_params(format!(
                    "Unsupported database schema version {version}"
                )))
            }
        }
        migration.commit()?;
        let db = Self {
            connection: Mutex::new(connection),
        };
        db.reconcile_active_runs()?;
        db.cleanup_expired()?;
        Ok(db)
    }

    fn conn(&self) -> DmcResult<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| DmcError::internal("Database connection lock was poisoned"))
    }

    pub fn insert_run_starting(
        &self,
        run_id: &str,
        instance_id: &str,
        clone_id: Option<&str>,
    ) -> DmcResult<()> {
        self.conn()?.execute(
            "INSERT INTO active_runs (run_id, instance_id, is_clone, clone_id, state, started_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'STARTING', unixepoch(), unixepoch())",
            params![run_id, instance_id, clone_id.is_some(), clone_id],
        )?;
        Ok(())
    }

    /// Store the OS process birth time as Unix nanoseconds. When using sysinfo,
    /// convert its whole-second start_time to nanoseconds before calling.
    pub fn mark_run_running(
        &self,
        run_id: &str,
        pid: u32,
        proc_start_time_ns: i64,
    ) -> DmcResult<()> {
        if pid == 0 || proc_start_time_ns <= 0 {
            return Err(DmcError::invalid_params("Process identity is incomplete"));
        }
        let changed = self.conn()?.execute(
            "UPDATE active_runs SET state = 'RUNNING', pid = ?2, proc_start_time_ns = ?3, updated_at = unixepoch()
             WHERE run_id = ?1 AND (state = 'STARTING' OR (state = 'RUNNING' AND pid = ?2 AND proc_start_time_ns = ?3))",
            params![run_id, pid, proc_start_time_ns],
        )?;
        if changed == 0 {
            return Err(DmcError::process_not_found(
                "No matching active run to mark running",
            ));
        }
        Ok(())
    }

    pub fn mark_run_exited(&self, run_id: &str) -> DmcResult<()> {
        let changed = self.conn()?.execute(
            "UPDATE active_runs SET state = 'EXITED', updated_at = unixepoch() WHERE run_id = ?1",
            [run_id],
        )?;
        if changed == 0 {
            return Err(DmcError::process_not_found("Run was not registered"));
        }
        Ok(())
    }

    pub fn list_non_exited_runs(&self) -> DmcResult<Vec<ActiveRunRecord>> {
        self.list_active(None)
    }

    pub fn list_active_for_instance(&self, id: &str) -> DmcResult<Vec<ActiveRunRecord>> {
        self.list_active(Some(id))
    }

    fn list_active(&self, id: Option<&str>) -> DmcResult<Vec<ActiveRunRecord>> {
        let conn = self.conn()?;
        let mut sql = String::from("SELECT run_id, instance_id, is_clone, clone_id, state, pid, proc_start_time_ns, started_at, updated_at
                                    FROM active_runs WHERE state != 'EXITED'");
        if id.is_some() {
            sql.push_str(" AND instance_id = ?1 COLLATE NOCASE");
        }
        sql.push_str(" ORDER BY started_at, run_id");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(id), read_run)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Keep unverified identities busy. Probe the OS outside a SQLite transaction,
    /// then compare the observed row before applying the result of the probe.
    pub fn reconcile_active_runs(&self) -> DmcResult<()> {
        self.reconcile(self.list_non_exited_runs()?)
    }

    pub(super) fn reconcile(&self, runs: Vec<ActiveRunRecord>) -> DmcResult<()> {
        let pids: Vec<_> = runs
            .iter()
            .filter_map(|run| run.pid.map(Pid::from_u32))
            .collect();
        if pids.is_empty() {
            return Ok(());
        }
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::new(),
        );
        self.reconcile_observations(runs, |pid| match system.process(Pid::from_u32(pid)) {
            Some(p) if p.status() == ProcessStatus::Zombie => ProcessIdentity::Gone,
            Some(p) if p.start_time() != 0 => ProcessIdentity::Started(p.start_time()),
            None if confirmed_absent(pid) => ProcessIdentity::Gone,
            _ => ProcessIdentity::Unknown,
        })
    }

    fn reconcile_observations(
        &self,
        runs: Vec<ActiveRunRecord>,
        observe: impl Fn(u32) -> ProcessIdentity,
    ) -> DmcResult<()> {
        for run in runs {
            let (Some(pid), Some(start_ns)) = (run.pid, run.proc_start_time_ns) else {
                continue;
            };
            if pid == 0 || start_ns <= 0 {
                continue;
            }
            let new_state = match observe(pid) {
                ProcessIdentity::Gone => "EXITED",
                ProcessIdentity::Started(sec) if sec != start_ns as u64 / 1_000_000_000 => "EXITED",
                ProcessIdentity::Started(_) if run.state == RunState::Starting => "RUNNING",
                _ => continue,
            };
            let old_state = if run.state == RunState::Starting {
                "STARTING"
            } else {
                "RUNNING"
            };
            self.conn()?.execute(
                "UPDATE active_runs SET state = ?1, updated_at = unixepoch()
                 WHERE run_id = ?2 AND state = ?3 AND pid = ?4 AND proc_start_time_ns = ?5",
                params![new_state, run.run_id, old_state, pid, start_ns],
            )?;
        }
        Ok(())
    }

    pub fn get(&self, key: &str) -> DmcResult<Option<String>> {
        Ok(self.conn()?.query_row(
            "SELECT value FROM cache_kv WHERE key = ?1 AND (expires_at IS NULL OR expires_at > unixepoch())",
            [key], |row| row.get(0),
        ).optional()?)
    }

    /// TTL is in seconds. None persists until removal, zero expires immediately.
    pub fn set_with_ttl(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> DmcResult<()> {
        let now = chrono::Utc::now().timestamp();
        let expires_at = ttl_secs
            .map(|ttl| {
                now.checked_add_unsigned(ttl)
                    .ok_or_else(|| DmcError::invalid_params("Cache TTL exceeds timestamp range"))
            })
            .transpose()?;
        self.conn()?.execute(
            "INSERT INTO cache_kv (key, value, expires_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at",
            params![key, value, expires_at],
        )?;
        Ok(())
    }

    /// Atomically spends the entry even if its expiry or caller's payload check fails.
    pub fn consume_once(&self, key: &str) -> DmcResult<Option<String>> {
        let mut conn = self.conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let entry: Option<(String, Option<i64>)> = tx
            .query_row(
                "DELETE FROM cache_kv WHERE key = ?1 RETURNING value, expires_at",
                [key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        tx.commit()?;
        let now = chrono::Utc::now().timestamp();
        Ok(entry
            .filter(|(_, expiry)| expiry.is_none_or(|time| time > now))
            .map(|(value, _)| value))
    }

    pub fn cleanup_expired(&self) -> DmcResult<usize> {
        Ok(self
            .conn()?
            .execute("DELETE FROM cache_kv WHERE expires_at <= unixepoch()", [])?)
    }
}

fn read_run(row: &Row<'_>) -> rusqlite::Result<ActiveRunRecord> {
    let state = match row.get_ref(4)?.as_str()? {
        "STARTING" => RunState::Starting,
        "RUNNING" => RunState::Running,
        "EXITED" => RunState::Exited,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(ActiveRunRecord {
        run_id: row.get(0)?,
        instance_id: row.get(1)?,
        is_clone: row.get(2)?,
        clone_id: row.get(3)?,
        state,
        pid: row.get(5)?,
        proc_start_time_ns: row.get(6)?,
        started_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

enum ProcessIdentity {
    Started(u64),
    Gone,
    Unknown,
}

#[cfg(unix)]
fn confirmed_absent(pid: u32) -> bool {
    const ESRCH: i32 = 3; // Linux and Darwin
                          // sysinfo can omit an inaccessible process. Signal 0 checks existence
                          // without sending a signal. Only ESRCH proves that the PID is gone.
    let Ok(pid) = i32::try_from(pid) else {
        return true;
    };
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // SAFETY: pid is positive, signal zero only probes the kernel PID table.
    unsafe { kill(pid, 0) == -1 && std::io::Error::last_os_error().raw_os_error() == Some(ESRCH) }
}

#[cfg(windows)]
fn confirmed_absent(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, HANDLE,
    };
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> HANDLE;
    }
    // SAFETY: read-only access, no inherited handle. Close our handle exactly once.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        CloseHandle(handle);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use tempfile::tempdir;

    #[test]
    fn migration_creates_all_tables_pragmas_and_search_triggers() -> DmcResult<()> {
        let root = tempdir()?;
        let path = root.path().join("app.db");
        let db = AppDb::open(&path)?;
        let conn = db.conn()?;
        let tables = conn.prepare(
            "SELECT name FROM pragma_table_list WHERE schema = 'main' AND name NOT LIKE 'sqlite_%'
             AND type IN ('table','virtual') ORDER BY name",
        )?.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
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
             (SELECT * FROM pragma_foreign_keys), (SELECT * FROM pragma_busy_timeout), (SELECT * FROM pragma_user_version)",
             [], |r| Ok((r.get::<_,String>(0)?,r.get::<_,i32>(1)?,r.get::<_,bool>(2)?,r.get::<_,i32>(3)?,r.get::<_,i32>(4)?)),
        )?;
        assert_eq!(settings, ("wal".into(), 2, true, 5000, 1));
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
        newer.pragma_update(None, "user_version", 2)?;
        drop(newer);
        assert!(AppDb::open(&path).is_err());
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
            11 => ProcessIdentity::Started(100),
            12 => ProcessIdentity::Started(105),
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
        assert_eq!(
            db.list_active_for_instance("other")?[0].clone_id.as_deref(),
            Some("clone")
        );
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
}
