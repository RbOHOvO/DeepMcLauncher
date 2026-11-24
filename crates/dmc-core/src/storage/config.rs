use std::path::{Path, PathBuf};

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::AppConfig;

use super::paths;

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
        let bytes =
            match paths::MetadataDir::open(&self.app_dir).and_then(|dir| dir.read("config.toml")) {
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
        paths::MetadataDir::open(&self.app_dir)?
            .replace("config.toml", toml::to_string_pretty(config)?.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn missing_default_overwrite_and_invalid_config() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        let mut config = store.load().unwrap();
        assert_eq!(config, AppConfig::default());
        store.save(&config).unwrap();
        config.data_root = Some(dir.path().join("game"));
        store.save(&config).unwrap();
        assert_eq!(store.load().unwrap(), config);
        fs::write(dir.path().join("config.toml"), b"[[broken").unwrap();
        assert!(store.load().is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
