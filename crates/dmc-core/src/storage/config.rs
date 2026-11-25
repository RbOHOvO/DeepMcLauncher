//! Loads and atomically saves the application configuration in config.toml.

use std::path::{Path, PathBuf};

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::AppConfig;

use super::{metadata_dir::MetadataDir, paths};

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
        let bytes = match MetadataDir::open(&self.app_dir).and_then(|dir| dir.read("config.toml")) {
            Ok(bytes) => bytes,
            Err(e) if e.code == ErrorCode::NotFound => return Ok(AppConfig::default()),
            Err(e) => return Err(e),
        };
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| DmcError::invalid_params("Non-UTF8 config.toml"))?;
        toml::from_str(text).map_err(|_| DmcError::invalid_params("Invalid config.toml"))
    }

    pub fn save(&self, config: &AppConfig) -> DmcResult<()> {
        paths::ensure_tree(&self.app_dir, &[])?;
        MetadataDir::open(&self.app_dir)?
            .replace("config.toml", toml::to_string_pretty(config)?.as_bytes())
    }
}

#[cfg(test)]
#[path = "tests/config.rs"]
mod tests;
