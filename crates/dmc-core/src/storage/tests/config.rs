//! Configuration persistence, schema version bounds, concurrency range and proxy userinfo tests.

use std::fs;

use super::*;
use crate::types::ProxyKind;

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

#[tokio::test]
async fn rejects_future_schema_invalid_concurrency_and_plaintext_proxy_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path());
    let baseline = AppConfig::default();
    store.save_async(baseline.clone()).await.unwrap();
    let baseline_bytes = fs::read(dir.path().join("config.toml")).unwrap();

    // A12: Future schema_version is rejected on save without overwriting existing file.
    let mut future_cfg = baseline.clone();
    future_cfg.schema_version = 99;
    assert_eq!(
        store.save(&future_cfg).unwrap_err().code,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        fs::read(dir.path().join("config.toml")).unwrap(),
        baseline_bytes
    );

    // A16: Out-of-range max_concurrency (0 or > 128) is rejected.
    for bad_conc in [0, 129, usize::MAX] {
        let mut bad = baseline.clone();
        bad.network.max_concurrency = bad_conc;
        assert_eq!(store.save(&bad).unwrap_err().code, ErrorCode::InvalidParams);
    }

    // A15: Plaintext userinfo or scheme in proxy_host or doh_url is rejected.
    for bad_host in [
        "alice:secret@proxy.example.com",
        "http://proxy.example.com",
        "proxy.example.com/path",
    ] {
        let mut bad = baseline.clone();
        bad.network.proxy_kind = ProxyKind::Http;
        bad.network.proxy_host = Some(bad_host.to_string());
        bad.network.proxy_port = Some(8080);
        assert_eq!(store.save(&bad).unwrap_err().code, ErrorCode::InvalidParams);
    }

    let mut bad_doh = baseline.clone();
    bad_doh.network.doh_url = Some("https://user:pass@dns.example.com/dns-query".to_string());
    assert_eq!(
        store.save(&bad_doh).unwrap_err().code,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        fs::read(dir.path().join("config.toml")).unwrap(),
        baseline_bytes
    );

    // A12: Future schema_version written externally is rejected on load while preserving raw file.
    let future_toml = "schema_version = 2\nnew_v2_field = \"keep_me\"\n";
    fs::write(dir.path().join("config.toml"), future_toml).unwrap();
    let err = store.load_async().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    assert_eq!(
        fs::read_to_string(dir.path().join("config.toml")).unwrap(),
        future_toml
    );
}
