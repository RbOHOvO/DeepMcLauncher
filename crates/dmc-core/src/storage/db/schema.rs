//! 嵌入式 SQLite 连接持久化参数配置与向前迁移脚本（4 张业务表 + 1 张 `trigram` FTS5 虚表，INV-06）。
//!
//! - 启动连接固定启用 `WAL`、`synchronous = FULL`、`foreign_keys = ON` 与 `busy_timeout = 5000ms`；
//! - `zh_mod_fts` 使用 `tokenize='trigram'` 支持无空格中文词组 0ms 子串检索（如搜「械动力」命中「机械动力」），
//!   并通过 `AFTER INSERT/DELETE/UPDATE` 三枚触发器与主表 `zh_mod_index` 实时同步。

use std::time::Duration;

use rusqlite::{Connection, TransactionBehavior};

use crate::error::{DmcError, DmcResult};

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
    data_root TEXT NOT NULL DEFAULT '',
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
    updated_at INTEGER NOT NULL,
    exit_code INTEGER,
    stopped_by_user INTEGER NOT NULL DEFAULT 0 CHECK (stopped_by_user IN (0, 1))
);
CREATE INDEX idx_active_runs_inst ON active_runs(instance_id, state);
CREATE TABLE cache_kv (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    expires_at INTEGER
);
CREATE INDEX idx_cache_kv_exp ON cache_kv(expires_at);
";

const SCHEMA_V1_TO_V2: &str = "
ALTER TABLE active_runs ADD COLUMN exit_code INTEGER;
ALTER TABLE active_runs ADD COLUMN stopped_by_user INTEGER NOT NULL DEFAULT 0 CHECK (stopped_by_user IN (0, 1));
";

/// 初始化数据库连接并升级到受支持的持久化结构。
pub(super) fn initialize(connection: &mut Connection) -> DmcResult<()> {
    connection.busy_timeout(Duration::from_secs(5))?;
    let mode: String = connection.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if mode != "wal" {
        return Err(DmcError::internal("SQLite could not enable WAL mode"));
    }
    connection.execute_batch(
        "PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -16384;",
    )?;
    let _ = connection.execute_batch("PRAGMA mmap_size = 67108864;");
    connection.set_prepared_statement_cache_capacity(32);
    let migration = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = migration.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    match version {
        0 => {
            migration.execute_batch(SCHEMA_V1)?;
            migration.pragma_update(None, "user_version", 2)?;
        }
        1 => {
            migration.execute_batch(SCHEMA_V1_TO_V2)?;
            migration.pragma_update(None, "user_version", 2)?;
        }
        2 | 3 => {}
        _ => {
            return Err(DmcError::invalid_params(format!(
                "Unsupported database schema version {version}"
            )))
        }
    }
    if version < 3 {
        let has_scope: bool = migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('trash_entries') WHERE name='data_root')",
            [], |row| row.get(0),
        )?;
        if !has_scope {
            migration.execute_batch(
                "ALTER TABLE trash_entries ADD COLUMN data_root TEXT NOT NULL DEFAULT ''",
            )?;
        }
        migration.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_trash_root_sha ON trash_entries(data_root, sha256)",
        )?;
        migration.pragma_update(None, "user_version", 3)?;
    }
    migration.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_active_runs_open
         ON active_runs(started_at, run_id) WHERE state != 'EXITED'",
    )?;
    migration.commit()?;
    Ok(())
}
