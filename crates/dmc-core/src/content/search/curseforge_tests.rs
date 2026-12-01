//! CurseForge v1 客户端、分区与加载器映射、第三方分发禁用提示及双源聚合离线单元测试。

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::Query;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::types::RedactedSecret;

#[test]
fn curseforge_class_loader_sort_and_id_mapping_match_v1_spec() {
    assert_eq!(class_id_for_type(Some("mod")), 6);
    assert_eq!(class_id_for_type(Some("modpack")), 4471);
    assert_eq!(class_id_for_type(Some("resourcepack")), 12);
    assert_eq!(class_id_for_type(Some("shader")), 6552);
    assert_eq!(class_id_for_type(Some("datapack")), 6945);
    assert_eq!(project_type_for_class_id(Some(4471)), "modpack");
    assert_eq!(project_type_for_class_id(Some(6552)), "shader");

    assert_eq!(mod_loader_type(LoaderKind::Forge), Some(1));
    assert_eq!(mod_loader_type(LoaderKind::Fabric), Some(4));
    assert_eq!(mod_loader_type(LoaderKind::Quilt), Some(5));
    assert_eq!(mod_loader_type(LoaderKind::NeoForge), Some(6));
    assert_eq!(mod_loader_type(LoaderKind::Vanilla), None);

    assert_eq!(parse_curseforge_id("cf:394468"), Some(394468));
    assert_eq!(parse_curseforge_id("394468"), Some(394468));
    assert_eq!(parse_curseforge_id("sodium"), None);
    assert!(is_prefixed_curseforge_id("cf:394468"));
    assert!(!is_prefixed_curseforge_id("394468"));

    assert!(is_valid_curseforge_download_url(
        "https://edge.forgecdn.net/files/9804/258/sodium.jar"
    ));
    assert!(is_valid_curseforge_download_url(
        "https://mediafilez.forgecdn.net/files/1234/567/pack.zip"
    ));
    assert!(!is_valid_curseforge_download_url(
        "https://evil.example.com/sodium.jar"
    ));
    assert!(!is_valid_curseforge_download_url(
        "https://user:pass@edge.forgecdn.net/files/1/2/a.jar"
    ));
}

#[test]
fn parses_curseforge_files_splits_loaders_and_flags_disabled_distribution() {
    let payload = json!({
        "data": [
            {
                "id": 9804258,
                "modId": 394468,
                "displayName": "Sodium 0.8.14 for Fabric 1.21.1",
                "fileName": "sodium-fabric-0.8.14.jar",
                "fileDate": "2026-11-25T02:40:49Z",
                "fileLength": 1578362,
                "downloadUrl": "https://edge.forgecdn.net/files/9804/258/sodium-fabric-0.8.14.jar",
                "hashes": [
                    { "value": "a9b9ad08e370740b69f103490879dba94e70ccec", "algo": 1 },
                    { "value": "be4a1406d884b782d56c73e06c9d875b", "algo": 2 }
                ],
                "gameVersions": ["Client", "Fabric", "Java 21", "1.21.1"],
                "isAvailable": true
            },
            {
                "id": 9804259,
                "modId": 394468,
                "displayName": "No Third-Party Build",
                "fileName": "restricted.jar",
                "fileDate": "2026-11-24T00:00:00Z",
                "fileLength": 512,
                "downloadUrl": null,
                "hashes": [],
                "gameVersions": ["NeoForge", "1.21.1"],
                "isAvailable": true
            }
        ]
    });
    let versions = parse_curseforge_files_response(
        &payload.to_string(),
        Some("https://www.curseforge.com/minecraft/mc-mods/sodium"),
    )
    .unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].source, "curseforge");
    assert!(versions[0].third_party_download_allowed);
    assert_eq!(versions[0].loaders, vec!["fabric"]);
    assert_eq!(versions[0].game_versions, vec!["1.21.1"]);
    assert_eq!(
        versions[0].files[0].hashes.get("sha1").map(String::as_str),
        Some("a9b9ad08e370740b69f103490879dba94e70ccec")
    );
    assert!(!versions[1].third_party_download_allowed);
    assert!(versions[1].files[0].url.is_empty());
    assert_eq!(
        versions[1].website_url.as_deref(),
        Some("https://www.curseforge.com/minecraft/mc-mods/sodium/files/9804259")
    );
    let err = third_party_distribution_disabled_error(
        &versions[1].files[0].filename,
        versions[1].website_url.as_deref(),
    );
    assert!(err.message.contains("restricted.jar"));
    assert!(err
        .hint
        .as_deref()
        .unwrap()
        .contains("https://www.curseforge.com/minecraft/mc-mods/sodium/files/9804259"));
}

#[test]
fn zh_index_enriches_curseforge_hits_by_curseforge_id() {
    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("app.db")).unwrap();
    seed_builtin_zh_index(&db).unwrap();
    assert!(db.zh_mod_curseforge_count().unwrap() >= 50);

    let payload = json!({
        "data": [{
            "id": 328085,
            "slug": "create-different-slug",
            "name": "Create",
            "summary": "Aesthetic technology",
            "classId": 6,
            "downloadCount": 120000000,
            "thumbsUpCount": 5000,
            "dateModified": "2026-11-20T00:00:00Z",
            "links": { "websiteUrl": "https://www.curseforge.com/minecraft/mc-mods/create" },
            "categories": [{ "slug": "technology" }],
            "latestFilesIndexes": [{ "gameVersion": "1.21.1" }]
        }]
    });
    let mut hits = parse_curseforge_search_response(&payload.to_string(), "mod").unwrap();
    assert_eq!(hits[0].project_id, "cf:328085");
    assert_eq!(hits[0].source, "curseforge");
    enrich_hits_with_zh_index(&db, &mut hits).unwrap();
    assert_eq!(hits[0].title, "机械动力 (Create)");
    assert_eq!(
        hits[0].mcmod_url.as_deref(),
        Some("https://www.mcmod.cn/class/2021.html")
    );
}

#[tokio::test]
async fn aggregated_search_queries_curseforge_with_header_and_handles_missing_key_calmly() {
    let expected_key = Arc::new("test-cf-api-key-fixture-999".to_owned());
    let key_for_search = Arc::clone(&expected_key);
    let key_for_mods = Arc::clone(&expected_key);

    let cf_app = Router::new()
        .route(
            "/v1/mods/search",
            get(
                move |headers: HeaderMap, Query(q): Query<HashMap<String, String>>| {
                    let key = Arc::clone(&key_for_search);
                    async move {
                        let got = headers
                            .get("x-api-key")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if got != key.as_str() {
                            return (StatusCode::FORBIDDEN, Json(json!({ "error": "forbidden" })));
                        }
                        assert_eq!(q.get("gameId").map(String::as_str), Some("432"));
                        assert_eq!(q.get("classId").map(String::as_str), Some("6"));
                        (
                            StatusCode::OK,
                            Json(json!({
                                "data": [{
                                    "id": 394468,
                                    "slug": "sodium",
                                    "name": "Sodium",
                                    "summary": "Fast rendering engine",
                                    "classId": 6,
                                    "downloadCount": 160000000,
                                    "thumbsUpCount": 12000,
                                    "dateModified": "2026-11-25T00:00:00Z",
                                    "links": { "websiteUrl": "https://www.curseforge.com/minecraft/mc-mods/sodium" },
                                    "categories": [{ "slug": "performance" }],
                                    "latestFilesIndexes": [{ "gameVersion": "1.21.1" }]
                                }],
                                "pagination": { "index": 0, "pageSize": 20, "resultCount": 1, "totalCount": 1 }
                            })),
                        )
                    }
                },
            ),
        )
        .route(
            "/v1/mods",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let key = Arc::clone(&key_for_mods);
                async move {
                    let got = headers
                        .get("x-api-key")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if got != key.as_str() {
                        return (StatusCode::FORBIDDEN, Json(json!({})));
                    }
                    let ids = body["modIds"].as_array().cloned().unwrap_or_default();
                    let data: Vec<Value> = ids
                        .into_iter()
                        .filter_map(|v| v.as_u64())
                        .map(|id| {
                            json!({
                                "id": id,
                                "slug": "sodium",
                                "name": "Sodium",
                                "summary": "Direct id match",
                                "classId": 6,
                                "downloadCount": 160000000,
                                "latestFilesIndexes": [{ "gameVersion": "1.21.1" }]
                            })
                        })
                        .collect();
                    (StatusCode::OK, Json(json!({ "data": data })))
                }
            }),
        );

    let mr_app = Router::new().route(
        "/v2/search",
        get(|| async {
            Json(json!({
                "hits": [{
                    "project_id": "AANobbMI",
                    "slug": "sodium",
                    "title": "Sodium",
                    "project_type": "mod",
                    "downloads": 200000000
                }],
                "total_hits": 1
            }))
        }),
    );

    let cf_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cf_addr = cf_listener.local_addr().unwrap();
    let cf_srv = tokio::spawn(async move {
        let _ = axum::serve(cf_listener, cf_app).await;
    });
    let mr_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mr_addr = mr_listener.local_addr().unwrap();
    let mr_srv = tokio::spawn(async move {
        let _ = axum::serve(mr_listener, mr_app).await;
    });

    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("app.db")).unwrap();
    seed_builtin_zh_index(&db).unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let mr = ModrinthClient::with_base_url(http.clone(), format!("http://{mr_addr}/v2"));
    let cf = CurseForgeClient::with_base_url(
        http,
        format!("http://{cf_addr}/v1"),
        RedactedSecret::new(expected_key.as_str()),
    );

    // 显式选择 CurseForge 但未配置 Key：平和返回空结果与提示，不报错。
    let missing = search_content_aggregated(
        &db,
        &mr,
        None,
        &ContentSearchRequest {
            query: "钠".into(),
            project_type: Some("mod".into()),
            source: Some("curseforge".into()),
            ..Default::default()
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(!missing.curseforge_configured);
    assert!(missing.hits.is_empty());
    assert!(missing.curseforge_notice.is_some());

    // 全部来源且配置了 Key：并行合并 Modrinth 与 CurseForge，且两者都补全双语标题。
    let both = search_content_aggregated(
        &db,
        &mr,
        Some(&cf),
        &ContentSearchRequest {
            query: "钠".into(),
            mc_version: Some("1.21.1".into()),
            loader: Some(LoaderKind::Fabric),
            project_type: Some("mod".into()),
            ..Default::default()
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(both.curseforge_configured);
    assert!(both.hits.len() >= 2);
    assert!(both
        .hits
        .iter()
        .any(|h| h.source == "modrinth" && h.project_id == "AANobbMI"));
    assert!(both.hits.iter().any(|h| h.source == "curseforge"
        && h.project_id == "cf:394468"
        && h.title == "钠 (Sodium)"));

    cf_srv.abort();
    mr_srv.abort();
}

#[tokio::test]
async fn curseforge_resolve_mod_id_by_slug_matches_exact_and_underscore_alias() {
    let app = Router::new().route(
        "/v1/mods/search",
        get(|Query(q): Query<HashMap<String, String>>| async move {
            let slug = q.get("slug").map(String::as_str).unwrap_or("");
            if slug == "ends-delight" {
                Json(json!({ "data": [{ "id": 662675, "slug": "ends-delight", "name": "End's Delight" }] }))
            } else {
                Json(json!({ "data": [] }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client =
        CurseForgeClient::with_base_url_anonymous(reqwest::Client::new(), format!("{base}/v1"));
    assert_eq!(
        client
            .resolve_mod_id_by_slug("ends-delight", CancellationToken::new())
            .await
            .unwrap(),
        Some(662675)
    );
    assert_eq!(
        client
            .resolve_mod_id_by_slug("ends_delight", CancellationToken::new())
            .await
            .unwrap(),
        Some(662675)
    );
    assert_eq!(
        client
            .resolve_mod_id_by_slug("missing-mod", CancellationToken::new())
            .await
            .unwrap(),
        None
    );
    srv.abort();
}

#[tokio::test]
async fn curseforge_get_mod_file_verifies_mod_id_and_falls_back_to_single_file_endpoint() {
    // 1. POST /v1/mods/files returns matching file and rejects mismatched mod_id
    let app_post = Router::new().route(
        "/v1/mods/files",
        post(|Json(body): Json<Value>| async move {
            let fid = body["fileIds"][0].as_u64().unwrap_or(0);
            let item = match fid {
                777001 => json!({
                    "id": 777001,
                    "modId": 394468,
                    "displayName": "Sodium Legacy 1.20.1",
                    "fileName": "sodium-1.20.1.jar",
                    "fileDate": "2024-01-01T00:00:00Z",
                    "fileLength": 1024,
                    "downloadUrl": "https://edge.forgecdn.net/files/7770/01/sodium-1.20.1.jar",
                    "hashes": [{ "algo": 1, "value": "0123456789abcdef0123456789abcdef01234567" }],
                    "gameVersions": ["Fabric", "1.20.1"],
                    "isAvailable": true
                }),
                777002 => json!({
                    "id": 777002,
                    "modId": 999999,
                    "displayName": "Other Mod File",
                    "fileName": "other.jar",
                    "fileLength": 512,
                    "downloadUrl": "https://edge.forgecdn.net/files/7770/02/other.jar",
                    "hashes": [{ "algo": 1, "value": "0123456789abcdef0123456789abcdef01234567" }],
                    "gameVersions": ["Fabric", "1.20.1"],
                    "isAvailable": true
                }),
                _ => return Json(json!({ "data": [] })),
            };
            Json(json!({ "data": [item] }))
        }),
    );
    let l1 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b1 = format!("http://{}", l1.local_addr().unwrap());
    let s1 = tokio::spawn(async move {
        let _ = axum::serve(l1, app_post).await;
    });
    let c1 = CurseForgeClient::with_base_url_anonymous(reqwest::Client::new(), format!("{b1}/v1"));
    let hit = c1
        .get_mod_file(394468, 777001, None, CancellationToken::new())
        .await
        .unwrap()
        .expect("matching mod_id must resolve");
    assert_eq!(hit.id, "777001");
    assert_eq!(hit.game_versions, vec!["1.20.1"]);
    assert_eq!(hit.loaders, vec!["fabric"]);
    // Cross-mod file ID must be rejected
    assert!(c1
        .get_mod_file(394468, 777002, None, CancellationToken::new())
        .await
        .unwrap()
        .is_none());
    s1.abort();

    // 2. When POST /v1/mods/files returns 404, falls back to GET /v1/mods/{modId}/files/{fileId}
    let app_get = Router::new().route(
        "/v1/mods/394468/files/888001",
        get(|| async {
            Json(json!({
                "data": {
                    "id": 888001,
                    "modId": 394468,
                    "displayName": "Sodium Older File",
                    "fileName": "sodium-old.jar",
                    "fileLength": 2048,
                    "downloadUrl": "https://edge.forgecdn.net/files/8880/01/sodium-old.jar",
                    "hashes": [{ "algo": 1, "value": "0123456789abcdef0123456789abcdef01234567" }],
                    "gameVersions": ["NeoForge", "1.21.1"],
                    "isAvailable": true
                }
            }))
        }),
    );
    let l2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b2 = format!("http://{}", l2.local_addr().unwrap());
    let s2 = tokio::spawn(async move {
        let _ = axum::serve(l2, app_get).await;
    });
    let c2 = CurseForgeClient::with_base_url_anonymous(reqwest::Client::new(), format!("{b2}/v1"));
    let fallback = c2
        .get_mod_file(394468, 888001, None, CancellationToken::new())
        .await
        .unwrap()
        .expect("GET fallback must resolve");
    assert_eq!(fallback.id, "888001");
    assert_eq!(fallback.loaders, vec!["neoforge"]);
    s2.abort();
}
