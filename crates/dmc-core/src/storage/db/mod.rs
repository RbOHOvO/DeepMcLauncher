//! Embedded SQLite state. Instance configuration lives exclusively in instance.toml.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

use crate::error::{DmcError, DmcResult};
use crate::types::{ActiveRunRecord, RunState};

mod schema;

#[derive(Debug)]
pub struct AppDb {
    connection: Mutex<Connection>,
}

impl AppDb {
    pub fn open(path: impl AsRef<Path>) -> DmcResult<Self> {
        let mut connection = Connection::open(path)?;
        schema::initialize(&mut connection)?;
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

    /// Records the spawned child `pid` while keeping the row in unverified `STARTING` state
    /// (`proc_start_time_ns = NULL`) when the OS birth timestamp cannot yet be determined (A3).
    pub fn record_run_starting_pid(&self, run_id: &str, pid: u32) -> DmcResult<()> {
        if pid == 0 {
            return Err(DmcError::invalid_params("Process PID cannot be zero"));
        }
        let changed = self.conn()?.execute(
            "UPDATE active_runs SET pid = ?2, updated_at = unixepoch()
             WHERE run_id = ?1 AND state = 'STARTING'",
            params![run_id, pid],
        )?;
        if changed == 0 {
            return Err(DmcError::process_not_found(
                "No matching STARTING run to attach PID",
            ));
        }
        Ok(())
    }

    /// Queries a single `active_runs` record by primary key `run_id` (including `EXITED`, A8).
    pub fn get_run(&self, run_id: &str) -> DmcResult<Option<ActiveRunRecord>> {
        Ok(self
            .conn()?
            .query_row(
                "SELECT run_id, instance_id, is_clone, clone_id, state, pid, proc_start_time_ns, started_at, updated_at
                 FROM active_runs WHERE run_id = ?1",
                [run_id],
                read_run,
            )
            .optional()?)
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
        self.query_active_runs("", &[])
    }

    /// Lists active/unverified runs for the formal instance only (`is_clone = 0`),
    /// ensuring an isolated clone test-run never locks formal instance edits or launches.
    pub fn list_active_for_instance(&self, id: &str) -> DmcResult<Vec<ActiveRunRecord>> {
        self.query_active_runs(
            " AND is_clone = 0 AND instance_id = ?1 COLLATE NOCASE",
            &[id],
        )
    }

    /// Lists active/unverified runs for `instance_id` including any associated isolated clones (`is_clone IN (0, 1)`),
    /// used by L3 `delete_instance_dir` to prevent deleting a parent instance while a clone is running.
    pub fn list_active_for_instance_including_clones(
        &self,
        id: &str,
    ) -> DmcResult<Vec<ActiveRunRecord>> {
        self.query_active_runs(" AND instance_id = ?1 COLLATE NOCASE", &[id])
    }

    /// Lists active/unverified runs for a specific isolated clone (`is_clone = 1 AND clone_id = ?1`).
    pub fn list_active_for_clone(&self, clone_id: &str) -> DmcResult<Vec<ActiveRunRecord>> {
        self.query_active_runs(
            " AND is_clone = 1 AND clone_id = ?1 COLLATE NOCASE",
            &[clone_id],
        )
    }

    fn query_active_runs(
        &self,
        extra_clause: &str,
        bind_params: &[&str],
    ) -> DmcResult<Vec<ActiveRunRecord>> {
        let conn = self.conn()?;
        let sql = format!(
            "SELECT run_id, instance_id, is_clone, clone_id, state, pid, proc_start_time_ns, started_at, updated_at
             FROM active_runs WHERE state != 'EXITED'{extra_clause} ORDER BY started_at, run_id"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bind_params), read_run)?;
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
#[path = "../tests/db.rs"]
mod tests;
