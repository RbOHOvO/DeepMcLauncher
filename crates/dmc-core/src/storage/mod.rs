//! 双根文件系统与持久化存储底座（`storage` 模块总入口）。
//!
//! 统一收口应用私有根（`<AppDir>`）与游戏数据根（`<DataRoot>`）路径管理、全局配置 `config.toml`、
//! 嵌入式 WAL `app.db`（进程与回收区/中文索引）、单源真值 `instance.toml` 原子事务以及 64 KiB 流式文件哈希。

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
