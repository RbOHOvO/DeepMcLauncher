//! Dual-root filesystem layout, configuration, durable run registry and instance coordination.
pub mod config;
pub mod db;
pub mod instances;
pub mod locks;
mod metadata_dir;
pub mod paths;

pub use config::ConfigStore;
pub use db::AppDb;
pub use instances::InstanceStore;
pub use locks::{AppLock, InstanceLockManager};
pub use paths::FsPaths;
