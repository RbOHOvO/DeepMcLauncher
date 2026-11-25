//! 双根文件系统与持久化存储底座（`storage` 模块总入口）。
//!
//! 统一收口应用私有根（`<AppDir>`）与游戏数据根（`<DataRoot>`）路径管理、全局配置 `config.toml`、
//! 嵌入式 WAL `app.db`（进程与回收区/中文索引）、单源真值 `instance.toml` 原子事务以及 64 KiB 流式文件哈希。

/// 桌面本机 HTTP API 的私有端点文件。
pub mod api_endpoint;
pub mod config;
pub mod db;
pub mod hash;
pub mod instances;
pub mod locks;
mod metadata_dir;
pub mod paths;
/// 轻快照、回滚预检与防半残恢复。
pub mod snapshots;
mod snapshots_io;
/// 本地回收区、文件恢复与淘汰。
pub mod trash;
/// 实例沙盒工作区的安全文件操作。
pub mod workspace;

pub use api_endpoint::*;
pub use config::ConfigStore;
pub use db::{AppDb, TrashEntryRecord, ZhModRecord, ZhModSearchHit};
pub use hash::{
    hash_file, hash_file_sync, sha1_file_sync, sha256_file_sync, verify_file_hash,
    verify_file_hash_sync, HASH_BUFFER_BYTES,
};
pub use instances::{
    compute_toml_fingerprint, BrokenInstanceDiagnostic, InstanceListOutcome, InstanceStore,
};
pub use locks::{validate_id, AppLock, InstanceLockManager};
pub use paths::FsPaths;

pub use snapshots::*;
pub use trash::*;
pub use workspace::*;

#[cfg(test)]
#[path = "tests/m2_storage.rs"]
mod m2_storage;
