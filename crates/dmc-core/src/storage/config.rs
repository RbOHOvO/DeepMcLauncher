//! Loads and atomically saves `<AppDir>/config.toml` with schema-version and network bounds checks.
//! 全局配置读写：强验 `schema_version`、`max_concurrency` 与无明文代理账密边界，提供阻塞池友好异步入口。

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::AppConfig;

use super::{metadata_dir::MetadataDir, paths};

/// Maximum accepted on-disk byte size for `<AppDir>/config.toml` (4 MiB).
pub const MAX_CONFIG_TOML_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct SchemaVersionProbe {
    schema_version: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct ConfigStore {
    app_dir: PathBuf,
}

impl ConfigStore {
    pub fn new(app_dir: impl AsRef<Path>) -> Self {
        Self {
            app_dir: app_dir.as_ref().to_owned(),
        }
    }

    pub fn load(&self) -> DmcResult<AppConfig> {
        let bytes = match MetadataDir::open(&self.app_dir)
            .and_then(|dir| dir.read_bounded("config.toml", MAX_CONFIG_TOML_BYTES))
        {
            Ok(bytes) => bytes,
            Err(e) if e.code == ErrorCode::NotFound => return Ok(AppConfig::default()),
            Err(e) => return Err(e),
        };
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| DmcError::invalid_params("Non-UTF8 config.toml"))?;
        if let Some(ver) = toml::from_str::<SchemaVersionProbe>(text)
            .ok()
            .and_then(|probe| probe.schema_version)
            .filter(|&ver| ver == 0 || ver > AppConfig::CURRENT_SCHEMA_VERSION)
        {
            return Err(DmcError::invalid_params(format!(
                "Unsupported config.toml schema_version {ver} (supported: 1..={})",
                AppConfig::CURRENT_SCHEMA_VERSION,
            )));
        }
        let config: AppConfig =
            toml::from_str(text).map_err(|_| DmcError::invalid_params("Invalid config.toml"))?;
        config.validate()?;
        Ok(config)
    }

    pub fn save(&self, config: &AppConfig) -> DmcResult<()> {
        config.validate()?;
        let encoded = toml::to_string_pretty(config)?;
        if encoded.len() as u64 > MAX_CONFIG_TOML_BYTES {
            return Err(DmcError::invalid_params(
                "Encoded config.toml exceeds 4 MiB limit",
            ));
        }
        paths::ensure_tree(&self.app_dir, &[])?;
        MetadataDir::open(&self.app_dir)?.replace("config.toml", encoded.as_bytes())
    }

    /// Loads `config.toml` on Tokio's blocking pool without stalling async worker threads.
    pub async fn load_async(&self) -> DmcResult<AppConfig> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.load())
            .await
            .map_err(|err| DmcError::internal(format!("Config load blocking task failed: {err}")))?
    }

    /// Validates and atomically persists `config.toml` on Tokio's blocking pool.
    pub async fn save_async(&self, config: AppConfig) -> DmcResult<()> {
        config.validate()?;
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.save(&config))
            .await
            .map_err(|err| DmcError::internal(format!("Config save blocking task failed: {err}")))?
    }
}

#[cfg(test)]
#[path = "tests/config.rs"]
mod tests;
