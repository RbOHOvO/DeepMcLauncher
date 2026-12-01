//! 嵌入式 SQLite 运行态与辅助索引存储（`AppDb`，`<AppDir>/app.db`）。
//!
//! 实例配置真值独占存于 `instance.toml`（INV-06），本库仅承载活跃进程登记（`active_runs` 三域隔离与 PID 出生时间防复用对账）、
//! 键值缓存与一次性确认令牌（`cache_kv` `DELETE ... RETURNING` 原子防重放），以及 M2 启用的回收区与中文词典表。

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};

use crate::mc::launcher::process_identity::{observe_process, ProcessIdentity};

use crate::error::{DmcError, DmcResult};
use crate::types::{ActiveRunRecord, RunState};

mod lease_registry;
mod m2_tables;
mod runs;
mod schema;
mod trash_queries;
mod zh_seed;

/// 回收区和中文索引的数据库记录。
pub use m2_tables::*;

const RUN_BY_ID: &str = "SELECT run_id, instance_id, is_clone, clone_id, state, pid, proc_start_time_ns, started_at, updated_at, exit_code, stopped_by_user
             FROM active_runs WHERE run_id = ?1";
const SQL_ACTIVE_RUNS_ALL: &str =
    "SELECT run_id, instance_id, is_clone, clone_id, state, pid, proc_start_time_ns, started_at, updated_at, exit_code, stopped_by_user
     FROM active_runs WHERE state != 'EXITED' ORDER BY started_at, run_id";
const SQL_ACTIVE_RUNS_FORMAL_INSTANCE: &str =
    "SELECT run_id, instance_id, is_clone, clone_id, state, pid, proc_start_time_ns, started_at, updated_at, exit_code, stopped_by_user
     FROM active_runs WHERE state != 'EXITED' AND is_clone = 0 AND instance_id = ?1 COLLATE NOCASE ORDER BY started_at, run_id";
const SQL_ACTIVE_RUNS_INSTANCE_WITH_CLONES: &str =
    "SELECT run_id, instance_id, is_clone, clone_id, state, pid, proc_start_time_ns, started_at, updated_at, exit_code, stopped_by_user
     FROM active_runs WHERE state != 'EXITED' AND instance_id = ?1 COLLATE NOCASE ORDER BY started_at, run_id";
const SQL_ACTIVE_RUNS_CLONE: &str =
    "SELECT run_id, instance_id, is_clone, clone_id, state, pid, proc_start_time_ns, started_at, updated_at, exit_code, stopped_by_user
     FROM active_runs WHERE state != 'EXITED' AND is_clone = 1 AND clone_id = ?1 COLLATE NOCASE ORDER BY started_at, run_id";

/// 嵌入式 SQLite 状态库句柄（内部以互斥锁串行化单连接访问，启动时自动执行迁移与崩溃进程对账）。
#[derive(Debug, Clone)]
pub struct AppDb {
    connection: Arc<Mutex<Connection>>,
    trash_root: Option<Arc<trash_queries::TrashRoot>>,
    pub(super) leases: Option<super::run_leases::RunLeases>,
}

impl AppDb {
    /// 打开或初始化 `app.db`，应用 WAL 与版本迁移后立即对账历史 `active_runs` 并清理过期键值。
    pub fn open(path: impl AsRef<Path>) -> DmcResult<Self> {
        let mut connection = Connection::open(path)?;
        schema::initialize(&mut connection)?;
        let db = Self {
            connection: Arc::new(Mutex::new(connection)),
            leases: None,
            trash_root: None,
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

    /// 在拉起子进程前预先写入 `STARTING` 状态行（崩溃窗口内无出生时间的 `STARTING` 会继续保护实例不被误写）。
    pub fn insert_run_starting(
        &self,
        run_id: &str,
        instance_id: &str,
        clone_id: Option<&str>,
    ) -> DmcResult<()> {
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO active_runs (run_id, instance_id, is_clone, clone_id, state, started_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'STARTING', unixepoch(), unixepoch())",
            params![run_id, instance_id, clone_id.is_some(), clone_id],
        )?;
        self.sync_run_lease(&tx, run_id, true)?;
        tx.commit()?;
        Ok(())
    }

    /// 当子进程已拉起但系统暂无法读取进程出生时间时，仅记录 `pid` 并保留未核实 `STARTING` 状态（`proc_start_time_ns = NULL`），
    /// 绝不伪造当前墙钟时间戳以免后续对账把仍在运行的 JVM 误判为 PID 复用退出。
    pub fn record_run_starting_pid(&self, run_id: &str, pid: u32) -> DmcResult<()> {
        if pid == 0 {
            return Err(DmcError::invalid_params("Process PID cannot be zero"));
        }
        let conn = self.conn()?;
        let changed = conn
            .prepare_cached(
                "UPDATE active_runs SET pid = ?2, updated_at = unixepoch()
             WHERE run_id = ?1 AND state = 'STARTING'",
            )?
            .execute(params![run_id, pid])?;
        if changed == 0 {
            return Err(DmcError::process_not_found(
                "No matching STARTING run to attach PID",
            ));
        }
        self.sync_run_lease(&conn, run_id, false)
    }

    /// 按主键 `run_id` 查询单条运行记录（包含已转入 `EXITED` 的记录及退出码/受控停机标记）。
    pub fn get_run(&self, run_id: &str) -> DmcResult<Option<ActiveRunRecord>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare_cached(RUN_BY_ID)?;
        Ok(stmt.query_row([run_id], read_run).optional()?)
    }

    /// 记录子进程 `pid` 与内核出生时间（Unix 纳秒，保留系统亚秒精度）并转入 `RUNNING`。
    pub fn mark_run_running(
        &self,
        run_id: &str,
        pid: u32,
        proc_start_time_ns: i64,
    ) -> DmcResult<()> {
        if pid == 0 || proc_start_time_ns <= 0 {
            return Err(DmcError::invalid_params("Process identity is incomplete"));
        }
        let conn = self.conn()?;
        let mut stmt = conn.prepare_cached(
            "UPDATE active_runs SET state = 'RUNNING', pid = ?2, proc_start_time_ns = ?3, updated_at = unixepoch()
             WHERE run_id = ?1 AND (state = 'STARTING' OR (state = 'RUNNING' AND pid = ?2 AND proc_start_time_ns = ?3))",
        )?;
        let changed = stmt.execute(params![run_id, pid, proc_start_time_ns])?;
        if changed == 0 {
            return Err(DmcError::process_not_found(
                "No matching active run to mark running",
            ));
        }
        self.sync_run_lease(&conn, run_id, false)
    }

    /// 将指定 `run_id` 标记为已退出（`EXITED`），并持久化真实退出码与是否受控停机。
    pub fn mark_run_exited_with_outcome(
        &self,
        run_id: &str,
        exit_code: Option<i32>,
        stopped_by_user: bool,
    ) -> DmcResult<()> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare_cached(
            "UPDATE active_runs
             SET state = 'EXITED', exit_code = ?2, stopped_by_user = ?3, updated_at = unixepoch()
             WHERE run_id = ?1",
        )?;
        let changed = stmt.execute(params![run_id, exit_code, stopped_by_user])?;
        if changed == 0 {
            return Err(DmcError::process_not_found("Run was not registered"));
        }
        self.sync_run_lease(&conn, run_id, false)
    }

    /// 将指定 `run_id` 标记为正常退出（`EXITED`、`exit_code = 0`；真实子进程退出请调用 `mark_run_exited_with_outcome`）。
    pub fn mark_run_exited(&self, run_id: &str) -> DmcResult<()> {
        self.mark_run_exited_with_outcome(run_id, Some(0), false)
    }

    /// 查询指定隔离副本最近登记的一条运行记录 ID（按插入顺序），用于阻断拿历史旧运行重签新改动。
    pub fn latest_clone_run_id(&self, clone_id: &str) -> DmcResult<Option<String>> {
        Ok(self
            .conn()?
            .prepare_cached(
                "SELECT run_id FROM active_runs
                 WHERE is_clone = 1 AND clone_id = ?1 COLLATE NOCASE
                 ORDER BY rowid DESC LIMIT 1",
            )?
            .query_row([clone_id], |row| row.get(0))
            .optional()?)
    }

    /// 列出全部未退出的运行记录（包含正式实例与全部隔离副本，供全局启动对账使用）。
    pub fn list_non_exited_runs(&self) -> DmcResult<Vec<ActiveRunRecord>> {
        self.query_active_runs(SQL_ACTIVE_RUNS_ALL, &[])
    }

    /// 仅列出指定正式实例自身的活跃/未核实记录（`is_clone = 0`），保证隔离副本试跑绝不锁死正式实例。
    pub fn list_active_for_instance(&self, id: &str) -> DmcResult<Vec<ActiveRunRecord>> {
        self.query_active_runs(SQL_ACTIVE_RUNS_FORMAL_INSTANCE, &[id])
    }

    /// 列出指定 `instance_id` 及其全部关联隔离副本的活跃记录（供 L3 删除父实例前拦截运行中副本）。
    pub fn list_active_for_instance_including_clones(
        &self,
        id: &str,
    ) -> DmcResult<Vec<ActiveRunRecord>> {
        self.query_active_runs(SQL_ACTIVE_RUNS_INSTANCE_WITH_CLONES, &[id])
    }

    /// 列出指定隔离副本 `clone_id` 的活跃记录（`is_clone = 1`），用于拦截同一副本并发双开。
    pub fn list_active_for_clone(&self, clone_id: &str) -> DmcResult<Vec<ActiveRunRecord>> {
        self.query_active_runs(SQL_ACTIVE_RUNS_CLONE, &[clone_id])
    }

    fn query_active_runs(
        &self,
        sql: &str,
        bind_params: &[&str],
    ) -> DmcResult<Vec<ActiveRunRecord>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare_cached(sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bind_params), read_run)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 向操作系统探测所有非 `EXITED` 进程的真实存活与出生时间（在 SQLite 事务外采样，再按观测行条件更新）；
    /// 出生时间缺失时，仅当内核确认 PID 已退出才解锁。
    pub fn reconcile_active_runs(&self) -> DmcResult<()> {
        self.reconcile(self.list_non_exited_runs()?)
    }

    /// 批量采样指定运行记录并提交进程状态对账。
    pub(super) fn reconcile(&self, runs: Vec<ActiveRunRecord>) -> DmcResult<()> {
        self.reconcile_observations(runs, observe_process)
    }

    fn reconcile_observations(
        &self,
        runs: Vec<ActiveRunRecord>,
        observe: impl Fn(u32) -> ProcessIdentity,
    ) -> DmcResult<()> {
        for run in runs {
            let Some(pid) = run.pid.filter(|pid| *pid != 0) else {
                continue;
            };
            let new_state = match (observe(pid), run.proc_start_time_ns.filter(|ns| *ns > 0)) {
                (ProcessIdentity::Gone, _) => "EXITED",
                (ProcessIdentity::Started(now), Some(birth))
                    if ProcessIdentity::ambiguous_start(now, birth) =>
                {
                    continue
                }
                (ProcessIdentity::Started(now), Some(birth))
                    if !ProcessIdentity::matches_start(now, birth) =>
                {
                    "EXITED"
                }
                (ProcessIdentity::Started(_), Some(_)) if run.state == RunState::Starting => {
                    "RUNNING"
                }
                _ => continue,
            };
            let old_state = if run.state == RunState::Starting {
                "STARTING"
            } else {
                "RUNNING"
            };
            self.conn()?
                .prepare_cached(
                    "UPDATE active_runs SET state = ?1, updated_at = unixepoch()
                 WHERE run_id = ?2 AND state = ?3 AND pid = ?4 AND proc_start_time_ns IS ?5",
                )?
                .execute(params![
                    new_state,
                    run.run_id,
                    old_state,
                    pid,
                    run.proc_start_time_ns
                ])?;
        }
        Ok(())
    }

    /// 读取未过期的 `cache_kv` 键值项。
    pub fn get(&self, key: &str) -> DmcResult<Option<String>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare_cached(
            "SELECT value FROM cache_kv WHERE key = ?1 AND (expires_at IS NULL OR expires_at > unixepoch())",
        )?;
        Ok(stmt.query_row([key], |row| row.get(0)).optional()?)
    }

    /// Read durable cleanup intents using a literal namespace prefix.
    pub(crate) fn keys_with_prefix(&self, prefix: &str) -> DmcResult<Vec<String>> {
        let conn = self.conn()?;
        let mut stmt =
            conn.prepare("SELECT key FROM cache_kv WHERE substr(key, 1, length(?1)) = ?1")?;
        let rows = stmt.query_map([prefix], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// 写入带可选秒级 TTL 的 `cache_kv` 条目（`None` 永不过期，`Some(0)` 立即过期）。
    pub fn set_with_ttl(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> DmcResult<()> {
        let now = chrono::Utc::now().timestamp();
        let expires_at = ttl_secs
            .map(|ttl| {
                now.checked_add_unsigned(ttl)
                    .ok_or_else(|| DmcError::invalid_params("Cache TTL exceeds timestamp range"))
            })
            .transpose()?;
        let conn = self.conn()?;
        let mut stmt = conn.prepare_cached(
            "INSERT INTO cache_kv (key, value, expires_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at",
        )?;
        stmt.execute(params![key, value, expires_at])?;
        Ok(())
    }

    /// 通过 `IMMEDIATE` 事务 + `DELETE ... RETURNING` 原子一次性消费令牌（防并发重放；即使已过期也会立即销毁）。
    pub fn consume_once(&self, key: &str) -> DmcResult<Option<String>> {
        let mut conn = self.conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let entry: Option<(String, Option<i64>)> = tx
            .prepare_cached("DELETE FROM cache_kv WHERE key = ?1 RETURNING value, expires_at")?
            .query_row([key], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        tx.commit()?;
        let now = chrono::Utc::now().timestamp();
        Ok(entry
            .filter(|(_, expiry)| expiry.is_none_or(|time| time > now))
            .map(|(value, _)| value))
    }

    /// 按键前缀清理 `cache_kv` 条目（用于镜像或网络配置热切换时失效旧元数据缓存）。
    pub fn delete_by_prefix(&self, prefix: &str) -> DmcResult<usize> {
        let mut pattern = String::with_capacity(prefix.len() + 4);
        for ch in prefix.chars() {
            if matches!(ch, '%' | '_' | '\\') {
                pattern.push('\\');
            }
            pattern.push(ch);
        }
        pattern.push('%');
        let conn = self.conn()?;
        let mut stmt = conn.prepare_cached("DELETE FROM cache_kv WHERE key LIKE ?1 ESCAPE '\\'")?;
        Ok(stmt.execute([pattern])?)
    }

    /// 清理所有已过期的 `cache_kv` 记录并返回删除行数。
    pub fn cleanup_expired(&self) -> DmcResult<usize> {
        Ok(self
            .conn()?
            .prepare_cached("DELETE FROM cache_kv WHERE expires_at <= unixepoch()")?
            .execute([])?)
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
        exit_code: row.get(9)?,
        stopped_by_user: row.get(10)?,
    })
}

#[cfg(test)]
#[path = "../tests/db.rs"]
mod tests;
