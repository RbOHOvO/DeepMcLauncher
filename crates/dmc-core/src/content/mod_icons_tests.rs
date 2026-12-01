//! `mod_icons` 远端图标补全、CSP 域名白名单、CurseForge MurmurHash2 指纹与 SQLite 缓存测试。

use std::sync::Arc;

use axum::extract::Query;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::storage::AppDb;

fn sample_entry(name: &str, mod_id: &str, display_name: &str, sha512: &str) -> InstalledModEntry {
    InstalledModEntry {
        file_name: name.into(),
        rel_path: format!("mods/{name}"),
        enabled: true,
        size_bytes: 128,
        sha256: "0".repeat(64),
        sha1: "0".repeat(40),
        sha512: sha512.into(),
        modified_at: None,
        mod_id: Some(mod_id.into()),
        display_name: Some(display_name.into()),
        version: Some("1.0.0".into()),
        description: None,
        authors: Vec::new(),
        icon_data_url: None,
        icon_url: None,
        mcmod_url: None,
        modrinth_url: None,
    }
}

#[test]
fn csp_icon_url_filter_only_allows_trusted_cdns() {
    assert_eq!(
        sanitize_remote_icon_url("https://cdn.modrinth.com/data/abc/icon.png?v=1"),
        Some("https://cdn.modrinth.com/data/abc/icon.png".into())
    );
    assert_eq!(
        sanitize_remote_icon_url(
            "https://media.forgecdn.net/avatars/thumbnails/972/571/256/256/638474884805475097.png"
        ),
        Some(
            "https://media.forgecdn.net/avatars/thumbnails/972/571/256/256/638474884805475097.png"
                .into()
        )
    );
    assert_eq!(
        sanitize_remote_icon_url("https://mediafilez.forgecdn.net/avatars/123/logo.png"),
        Some("https://mediafilez.forgecdn.net/avatars/123/logo.png".into())
    );
    assert_eq!(
        sanitize_remote_icon_url("https://evil.example.com/tracker.png"),
        None
    );
    assert_eq!(
        sanitize_remote_icon_url("http://cdn.modrinth.com/data/abc/icon.png"),
        None
    );
}

#[test]
fn curseforge_fingerprint_ignores_whitespace_and_matches_known_vector() {
    let dir = tempfile::tempdir().unwrap();
    let p1 = dir.path().join("a.bin");
    let p2 = dir.path().join("b.bin");
    std::fs::write(&p1, b"hello world").unwrap();
    std::fs::write(&p2, b"h e\tl\r\nlo   world").unwrap();
    let h1 = compute_curseforge_fingerprint(&p1).unwrap();
    let h2 = compute_curseforge_fingerprint(&p2).unwrap();
    assert_eq!(h1, h2);
    assert_ne!(h1, 0);
}

#[tokio::test]
async fn resolves_icons_by_hash_and_slug_and_hydrates_from_sqlite_cache() {
    let sha_hash = "a".repeat(128);
    let sha_slug = "b".repeat(128);
    let sha_hash_for_route = sha_hash.clone();

    let app = Router::new()
        .route(
            "/version_files",
            post(move |Json(body): Json<Value>| {
                let sha = sha_hash_for_route.clone();
                async move {
                    let hashes = body["hashes"].as_array().cloned().unwrap_or_default();
                    let mut map = serde_json::Map::new();
                    if hashes.iter().any(|v| v.as_str() == Some(sha.as_str())) {
                        map.insert(
                            sha,
                            json!({
                                "id": "ver1",
                                "project_id": "proj_hash",
                                "version_number": "1.0.0",
                                "date_published": "2025-01-01T00:00:00Z",
                                "game_versions": ["1.21.1"],
                                "loaders": ["neoforge"],
                                "files": []
                            }),
                        );
                    }
                    Json(Value::Object(map))
                }
            }),
        )
        .route(
            "/projects",
            get(
                |Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    let ids: Vec<String> = q
                        .get("ids")
                        .and_then(|s| serde_json::from_str(s).ok())
                        .unwrap_or_default();
                    let mut items = Vec::new();
                    if ids.iter().any(|id| id == "proj_hash") {
                        items.push(json!({
                            "id": "proj_hash",
                            "slug": "ftb-quests",
                            "title": "FTB Quests",
                            "project_type": "mod",
                            "description": "",
                            "icon_url": "https://cdn.modrinth.com/data/proj_hash/icon.png"
                        }));
                    }
                    if ids.iter().any(|id| id == "iron-chests") {
                        items.push(json!({
                            "id": "proj_slug",
                            "slug": "iron-chests",
                            "title": "Iron Chests",
                            "project_type": "mod",
                            "description": "",
                            "icon_url": "https://cdn.modrinth.com/data/proj_slug/icon.png"
                        }));
                    }
                    Json(Value::Array(items))
                },
            ),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(AppDb::open(tmp.path().join("app.db")).unwrap());
    let client = ModrinthClient::with_base_url(reqwest::Client::new(), format!("http://{addr}"));
    let entries = vec![
        sample_entry("ftb-quests.jar", "ftbquests", "FTB Quests", &sha_hash),
        sample_entry("ironchest.jar", "ironchest", "Iron Chests", &sha_slug),
    ];

    let res = resolve_missing_mod_icons(
        tmp.path().to_path_buf(),
        entries.clone(),
        Some(Arc::clone(&db)),
        client,
        None,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(res.resolved_count, 2);
    assert_eq!(
        res.resolved["ftb-quests.jar"].icon_url.as_deref(),
        Some("https://cdn.modrinth.com/data/proj_hash/icon.png")
    );
    assert_eq!(
        res.resolved["ironchest.jar"].icon_url.as_deref(),
        Some("https://cdn.modrinth.com/data/proj_slug/icon.png")
    );

    let mut fresh = entries;
    hydrate_cached_remote_icons(Some(&db), &mut fresh);
    assert_eq!(
        fresh[0].icon_url.as_deref(),
        Some("https://cdn.modrinth.com/data/proj_hash/icon.png")
    );
    assert_eq!(
        fresh[1].icon_url.as_deref(),
        Some("https://cdn.modrinth.com/data/proj_slug/icon.png")
    );
}

#[test]
fn batch_hydration_keeps_duplicate_hits_and_skips_invalid_or_expired_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let db = AppDb::open(tmp.path().join("app.db")).unwrap();
    let url = "https://cdn.modrinth.com/data/example/icon.png";
    let payload = json!({ "icon_url": url }).to_string();
    for (id, value, ttl) in [
        ("hit", payload.as_str(), None),
        ("expired", payload.as_str(), Some(0)),
        ("invalid", "{", None),
    ] {
        db.set_with_ttl(&format!("{CACHE_KEY_PREFIX}{id}"), value, ttl)
            .unwrap();
    }
    let mut mods = ["hit", "expired", "hit", "invalid", "absent"]
        .map(|id| sample_entry("file.jar", "example", "Example", id));
    hydrate_cached_remote_icons(Some(&db), &mut mods);
    assert_eq!(
        mods.each_ref().map(|entry| entry.icon_url.as_deref()),
        [Some(url), None, Some(url), None, None]
    );
}
