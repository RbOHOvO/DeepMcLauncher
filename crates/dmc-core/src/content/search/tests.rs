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

#[tokio::test]
async fn pinyin_alias_resolves_through_search_content_and_caps_broad_fanout() {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use axum::extract::Query;
    use axum::routing::get;
    use axum::{Json, Router};

    let hits_count = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits_count);
    let app = Router::new().route(
        "/v2/search",
        get(move |Query(q): Query<HashMap<String, String>>| {
            let hits = Arc::clone(&hits_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let query = q.get("query").cloned().unwrap_or_default();
                let payload = if query == "create" {
                    json!({
                        "hits": [{"project_id": "p_create", "slug": "create", "title": "Create", "downloads": 999}],
                        "total_hits": 1
                    })
                } else {
                    json!({"hits": [], "total_hits": 0})
                };
                Json(payload)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("app.db")).unwrap();
    seed_builtin_zh_index(&db).unwrap();
    let client = ModrinthClient::with_base_url(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        format!("http://{addr}/v2"),
    );

    let pinyin = search_content_with_zh_index(
        &db,
        &client,
        &ContentSearchRequest {
            query: "jxdl".into(),
            ..Default::default()
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(!pinyin.local_hits.is_empty());
    assert_eq!(pinyin.hits.len(), 1);
    assert_eq!(pinyin.hits[0].slug, "create");
    assert_eq!(pinyin.hits[0].title, "机械动力 (Create)");

    hits_count.store(0, Ordering::SeqCst);
    let broad = search_content_with_zh_index(
        &db,
        &client,
        &ContentSearchRequest {
            query: "优化".into(),
            limit: 50,
            ..Default::default()
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(broad.local_hits.len() > 5);
    assert!(hits_count.load(Ordering::SeqCst) <= 5);

    srv.abort();
}

#[test]
fn dictionary_queries_keep_literal_wildcards_and_batched_slug_order() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("app.db");
    let db = AppDb::open(&path).unwrap();
    seed_builtin_zh_index(&db).unwrap();
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute(
        "INSERT INTO zh_mod_index(modrinth_slug,en_name,zh_name,updated_at)
        VALUES ('iris','wrong','later duplicate','today'), ('literal','50%_off','优惠','today')",
        [],
    )
    .unwrap();
    for (query, slug) in [("钠", "sodium"), ("虹膜", "iris"), ("机械动力", "create")] {
        assert!(db
            .search_zh_mods(query, 100)
            .unwrap()
            .iter()
            .any(|h| h.modrinth_slug.as_deref() == Some(slug)));
    }
    for query in ["%", "_"] {
        let rows = db.search_zh_mods(query, 100).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].modrinth_slug.as_deref(), Some("literal"));
    }
    assert!(db
        .search_zh_mods("不存在的测试名称", 100)
        .unwrap()
        .is_empty());
    let mut hits = parse_modrinth_search_response(
        &json!({"hits":[
            {"project_id":"1","slug":"iris","title":"1"},
            {"project_id":"2","slug":"unknown","title":"2"},
            {"project_id":"3","slug":"create","title":"3"},
            {"project_id":"4","slug":"iris","title":"4"}
        ]})
        .to_string(),
    )
    .unwrap();
    enrich_hits_with_zh_index(&db, &mut hits).unwrap();
    let titles: Vec<_> = hits.iter().map(|h| h.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "虹膜光影 (Iris Shaders)",
            "2",
            "机械动力 (Create)",
            "虹膜光影 (Iris Shaders)"
        ]
    );
}

#[test]
fn pcl_default_mod_recommendation_excludes_libraries_and_supports_category_and_datapack() {
    let default_mod = ContentSearchRequest {
        project_type: Some("mod".into()),
        ..Default::default()
    };
    assert_eq!(resolve_modrinth_index(&default_mod), "follows");
    assert_eq!(
        build_modrinth_facets(&default_mod),
        json!([["project_type:mod"], ["categories!=library"]])
    );

    let library_browse = ContentSearchRequest {
        project_type: Some("mod".into()),
        category: Some("library".into()),
        ..Default::default()
    };
    assert_eq!(
        build_modrinth_facets(&library_browse),
        json!([["categories:library"], ["project_type:mod"]])
    );

    let downloads_sort = ContentSearchRequest {
        project_type: Some("mod".into()),
        sort: Some("downloads".into()),
        ..Default::default()
    };
    assert_eq!(resolve_modrinth_index(&downloads_sort), "downloads");
    assert_eq!(
        build_modrinth_facets(&downloads_sort),
        json!([["project_type:mod"]])
    );

    let datapack_req = ContentSearchRequest {
        project_type: Some("datapack".into()),
        mc_version: Some("1.21.4".into()),
        category: Some("worldgen".into()),
        offset: 20,
        limit: 20,
        ..Default::default()
    };
    assert_eq!(resolve_modrinth_index(&datapack_req), "follows");
    assert_eq!(
        build_modrinth_facets(&datapack_req),
        json!([
            ["versions:1.21.4"],
            ["categories:worldgen"],
            ["project_type:datapack"]
        ])
    );
}
