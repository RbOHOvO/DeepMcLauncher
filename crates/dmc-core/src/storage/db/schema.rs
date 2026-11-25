//! Configures SQLite durability and applies versioned schema migrations.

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

pub(super) fn initialize(connection: &mut Connection) -> DmcResult<()> {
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
    Ok(())
}
