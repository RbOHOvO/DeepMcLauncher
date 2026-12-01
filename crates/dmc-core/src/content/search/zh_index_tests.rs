//! 用真实旧库、FTS5 和独立读连接验证词典增量迁移、失败回滚及热路径零写入。

use rusqlite::Connection;

use super::*;

fn create_rowid(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT rowid FROM zh_mod_index WHERE modrinth_slug = 'create'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn changed_snapshot_updates_same_row_and_fts_preserving_unrelated_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    let db = AppDb::open(&path).unwrap();
    let conn = Connection::open(&path).unwrap();

    // 重现上一版本快照，条数和 CurseForge 覆盖度均足以误导旧的跳过条件。
    let mut old_records = builtin_zh_mod_records();
    let old_create = old_records
        .iter_mut()
        .find(|row| row.modrinth_slug.as_deref() == Some("create"))
        .unwrap();
    old_create.zh_name = "过时的译名".into();
    old_create.aliases = "过时的别名".into();
    old_create.curseforge_id = None;
    let old_digest = snapshot_digest(&old_records);
    assert_ne!(old_digest, builtin_zh_mod_digest());
    let original_count = db
        .apply_builtin_zh_snapshot(&old_digest, || old_records)
        .unwrap();
    let original_id = create_rowid(&conn);
    conn.execute(
        "INSERT INTO zh_mod_index (modrinth_slug, en_name, zh_name, updated_at)
         VALUES ('custom', 'Custom', '外部词条', 'today')",
        [],
    )
    .unwrap();
    assert_eq!(db.search_zh_mods("过时的", 8).unwrap().len(), 1);
    assert_eq!(seed_builtin_zh_index(&db).unwrap(), 1);
    assert_eq!(db.zh_mod_count().unwrap(), original_count + 1);
    assert_eq!(create_rowid(&conn), original_id);
    let fixed = db.lookup_zh_mod_by_curseforge_id(328085).unwrap().unwrap();
    assert_eq!(fixed.zh_name, "机械动力");
    assert!(fixed.aliases.contains("jxdl"));
    assert_eq!(db.search_zh_mods("械动力", 8).unwrap().len(), 1);
    assert!(db.search_zh_mods("过时的", 8).unwrap().is_empty());
    assert_eq!(db.search_zh_mods("外部词", 8).unwrap().len(), 1);
}

#[test]
fn current_digest_uses_read_only_fast_path_and_empty_table_is_reseeded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    let db = AppDb::open(&path).unwrap();
    let count = seed_builtin_zh_index(&db).unwrap();
    let conn = Connection::open(path).unwrap();
    let data_version = || {
        conn.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let before = data_version();
    assert_eq!(
        db.get("zh_mod_builtin_digest").unwrap().as_deref(),
        Some(builtin_zh_mod_digest())
    );
    assert_eq!(seed_builtin_zh_index(&db).unwrap(), 0);
    assert_eq!(data_version(), before, "热路径不可提交任何数据页");
    conn.execute("DELETE FROM zh_mod_index", []).unwrap();
    assert_eq!(seed_builtin_zh_index(&db).unwrap(), count);
}

#[test]
fn missing_digest_merges_unique_encyclopedia_row_but_preserves_shared_page_variants() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    let db = AppDb::open(&path).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "INSERT INTO zh_mod_index (mcmod_id, en_name, zh_name, updated_at)
         VALUES (2021, 'Create', '旧译名', 'old'), (8566, 'Community notes', '自定义光影', 'old');",
    )
    .unwrap();
    let old_id: i64 = conn
        .query_row(
            "SELECT rowid FROM zh_mod_index WHERE mcmod_id=2021",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let count = seed_builtin_zh_index(&db).unwrap();
    assert_eq!(db.zh_mod_count().unwrap(), count + 1);
    assert_eq!(create_rowid(&conn), old_id);
    for slug in ["complementary-unbound", "complementary-reimagined"] {
        assert_eq!(
            db.lookup_zh_mod_by_slug(slug).unwrap().unwrap().mcmod_id,
            Some(8566)
        );
    }
    assert_eq!(db.search_zh_mods("自定义", 8).unwrap().len(), 1);
}

#[test]
fn migration_failure_rolls_back_dictionary_fts_and_digest_together() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    let db = AppDb::open(&path).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_digest BEFORE INSERT ON cache_kv WHEN new.key='zh_mod_builtin_digest'
         BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;"
    ).unwrap();
    assert!(seed_builtin_zh_index(&db).is_err());
    assert_eq!(db.zh_mod_count().unwrap(), 0);
    assert!(db.get("zh_mod_builtin_digest").unwrap().is_none());
    assert!(db.search_zh_mods("械动力", 8).unwrap().is_empty());
    conn.execute("DROP TRIGGER reject_digest", []).unwrap();
    assert_eq!(
        seed_builtin_zh_index(&db).unwrap(),
        builtin_zh_mod_records().len()
    );
}

#[test]
fn hits_without_project_keys_still_sanitize_icon_url() {
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::open(dir.path().join("app.db")).unwrap();
    let mut hits = vec![serde_json::from_value(serde_json::json!({
        "project_id": "unknown", "slug": "", "title": "Custom",
        "icon_url": "https://name:fake@cdn.example/icon.png?signed=query#private"
    }))
    .unwrap()];
    enrich_hits_with_zh_index(&db, &mut hits).unwrap();
    assert_eq!(
        hits[0].icon_url.as_deref(),
        Some("https://<REDACTED:proxy_auth>@cdn.example/icon.png")
    );
}
