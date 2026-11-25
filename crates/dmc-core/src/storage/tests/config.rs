//! Configuration persistence and default-value tests.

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
