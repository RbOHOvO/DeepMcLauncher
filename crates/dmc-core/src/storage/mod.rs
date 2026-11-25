//! Dual-root filesystem layout, configuration, durable run registry and instance coordination.
//! 双根存储底座：涵盖路径与同卷校验、`config.toml`、WAL `app.db`、单源真值 `instance.toml` 与流式文件哈希。

pub mod config;
pub mod db;
pub mod hash;
pub mod instances;
pub mod locks;
mod metadata_dir;
pub mod paths;

pub use config::ConfigStore;
pub use db::AppDb;
pub use hash::{
    hash_file, hash_file_sync, sha1_file_sync, sha256_file_sync, verify_file_hash,
    verify_file_hash_sync, HASH_BUFFER_BYTES,
};
pub use instances::{
    compute_toml_fingerprint, BrokenInstanceDiagnostic, InstanceListOutcome, InstanceStore,
};
pub use locks::{validate_id, AppLock, InstanceLockManager};
pub use paths::FsPaths;
