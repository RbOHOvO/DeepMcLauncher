//! Source-index failures leave the committed mutation receipt available to the caller.

use super::*;

#[test]
fn source_cache_failure_returns_warning_on_committed_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    let db = AppDb::open(&path).unwrap();
    rusqlite::Connection::open(path).unwrap().execute_batch(
        "CREATE TRIGGER fail_cache BEFORE INSERT ON cache_kv BEGIN SELECT RAISE(FAIL,'full'); END;"
    ).unwrap();
    let mut outcome = ModMutationResult {
        mutation_rev: 7,
        warnings: vec![],
        pre_snapshot_id: Some("before".into()),
        changed_paths: vec!["mods/test.jar".into()],
        before_fingerprints: Default::default(),
        after_fingerprints: Default::default(),
    };
    let source = serde_json::from_value(serde_json::json!({
        "filename":"test.jar", "url":"https://cdn.modrinth.com/data/test/test.jar"
    }))
    .unwrap();
    record_sources(
        &mut outcome,
        &db,
        &[source],
        &[(PathBuf::new(), "abc".into())],
    );
    assert_eq!(outcome.mutation_rev, 7);
    assert_eq!(outcome.changed_paths, ["mods/test.jar"]);
    assert_eq!(outcome.warnings.len(), 1);
}
