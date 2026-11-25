//! 中文索引、Modrinth 请求过滤和离线响应解析夹具。

use serde_json::json;

use super::*;

#[test]
fn builtin_index_seeds_once_and_supports_short_and_long_queries() {
    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("app.db")).unwrap();
    let count = seed_builtin_zh_index(&db).unwrap();
    assert!(count >= 40);
    assert_eq!(seed_builtin_zh_index(&db).unwrap(), 0);
    assert_eq!(db.zh_mod_count().unwrap(), count);
    for query in ["机", "动力", "机械动力", "jxdl"] {
        assert!(search_zh_local(&db, query, 10)
            .unwrap()
            .iter()
            .any(|hit| hit.modrinth_slug.as_deref() == Some("create")));
    }
    let linked = search_zh_local(&db, "连锁", 20).unwrap();
    for slug in ["ftb-ultimine", "veinmining"] {
        assert!(linked
            .iter()
            .any(|hit| hit.modrinth_slug.as_deref() == Some(slug)));
    }
    assert!(search_zh_local(&db, "\"%", 10).unwrap().is_empty());
    assert!(contains_cjk("alias𠀀"));
    assert!(!contains_cjk("alias-é"));
}

#[test]
fn search_facets_and_response_enrichment_use_exact_slug() {
    let req = ContentSearchRequest {
        query: "机械动力".into(),
        mc_version: Some("1.21.1".into()),
        loader: Some(LoaderKind::NeoForge),
        project_type: Some("mod".into()),
        ..Default::default()
    };
    assert_eq!(
        build_modrinth_facets(&req),
        json!([
            ["versions:1.21.1"],
            ["categories:neoforge"],
            ["project_type:mod"]
        ])
    );
    let raw = json!({
        "hits": [
            {"project_id": "project-a", "slug": "create", "title": "Create", "downloads": 42,
                "icon_url": "https://user:password@cdn.modrinth.com/icon.png"},
            {"project_id": "project-b", "slug": "create-addon", "title": "Create Addon"},
            {"project_id": "project-c", "slug": null, "title": "Custom Project"}
        ],
        "total_hits": 3
    });
    let mut hits = parse_modrinth_search_response(&raw.to_string()).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("app.db")).unwrap();
    seed_builtin_zh_index(&db).unwrap();
    enrich_hits_with_zh_index(&db, &mut hits).unwrap();
    assert_eq!(hits[0].title, "机械动力 (Create)");
    assert_eq!(
        hits[0].mcmod_url.as_deref(),
        Some("https://www.mcmod.cn/class/2021.html")
    );
    assert!(!hits[0].icon_url.as_deref().unwrap().contains("password"));
    assert_eq!(hits[1].title, "Create Addon");
    assert_eq!(hits[2].slug, "");
    assert_eq!(format_bilingual_title(None, "Create"), "Create");
    assert_eq!(format_bilingual_title(Some("  "), "Create"), "Create");
}

#[test]
fn parses_version_arrays_and_hash_maps_without_echoing_payloads() {
    let hash = "a".repeat(128);
    let raw = json!({
        "id": "version-a", "project_id": "project-a", "version_number": "1.2.0",
        "date_published": "2025-06-10T12:00:00Z",
        "game_versions": ["1.21.1"], "loaders": ["fabric"],
        "files": [{
            "filename": "test.jar", "url": "https://user:password@cdn.modrinth.com/test.jar",
            "primary": true, "size": 10, "hashes": {"sha512": hash}
        }]
    });
    let versions = parse_modrinth_versions_response(&json!([raw]).to_string()).unwrap();
    let map = parse_modrinth_hash_map(&json!({hash.clone(): raw}).to_string()).unwrap();
    assert_eq!(&map[&hash], &versions[0]);
    assert!(versions[0].supports(LoaderKind::Fabric, "1.21.1"));
    assert!(!versions[0].supports(LoaderKind::Forge, "1.21.1"));
    assert!(!versions[0].files[0].url.contains("password"));
    let err = parse_modrinth_hash_map(r#"{ "credential": "private-payload" }"#).unwrap_err();
    assert!(!err.message.contains("private-payload"));
}

#[tokio::test]
async fn pre_cancelled_search_returns_before_network() {
    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("app.db")).unwrap();
    let client = ModrinthClient::new(reqwest::Client::new());
    let token = CancellationToken::new();
    token.cancel();
    let err = search_content_with_zh_index(&db, &client, &ContentSearchRequest::default(), token)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);
}
