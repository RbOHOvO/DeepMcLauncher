//! Dual-root directory layout, `config.toml`, single-source-of-truth `instance.toml`,
//! 4-table + FTS5 SQLite store, lightweight snapshots, trash, and `pending_op.json` recovery.
//!
//! Owned by the M1/M2 storage track (`crates/dmc-core/src/storage/`).
