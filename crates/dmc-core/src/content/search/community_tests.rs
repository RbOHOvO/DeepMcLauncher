//! MCIM 零密钥 CurseForge 镜像、BBSMC 中文整合包市场与 MC百科在线解析单元测试。

use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::commands::{CommandDispatcher, DispatchChannel};
use crate::storage::FsPaths;
use crate::{AppCore, CallRequest};

#[test]
fn bbsmc_id_url_classification_and_tagging_cover_all_three_download_modes() {
    assert_eq!(parse_bbsmc_id("bbsmc:e11vzqXl"), Some("e11vzqXl"));
    assert_eq!(
        parse_bbsmc_id("BBSMC:utopia-journey"),
        Some("utopia-journey")
    );
    assert_eq!(parse_bbsmc_id("../evil"), None);
    assert!(is_prefixed_bbsmc_id("bbsmc:vefc"));
    assert!(!is_prefixed_bbsmc_id("vefc"));

    assert_eq!(
        parse_curseforge_web_download_url(
            "https://www.curseforge.com/minecraft/modpacks/zombiecraft-apocalypse/download/7885976"
        ),
        Some(("zombiecraft-apocalypse".to_owned(), 7885976))
    );
    assert_eq!(
        parse_curseforge_web_download_url("https://pan.quark.cn/s/abc123"),
        None
    );

    // 1. 直链 CDN .mrpack（如末日狂徒）
    let mut direct_ver: ModrinthVersion = serde_json::from_value(json!({
        "id": "v_mrkt",
        "project_id": "mrkt",
        "version_number": "5.0.5",
        "date_published": "2026-01-01T00:00:00Z",
        "game_versions": ["1.20.1"],
        "loaders": ["forge"],
        "files": [{
            "hashes": { "sha1": "0123456789abcdef0123456789abcdef01234567" },
            "url": "https://cdn.bbsmc.net/bbsmc/data/mrkt/pack.mrpack",
            "filename": "pack.mrpack",
            "primary": true,
            "size": 1024
        }]
    }))
    .unwrap();
    tag_bbsmc_version(&mut direct_ver, "mrkt", "modpack");
    assert_eq!(direct_ver.source, "bbsmc");
    assert!(direct_ver.third_party_download_allowed);
    assert!(matches!(
        classify_bbsmc_version(&direct_ver, |_| true),
        Some(BbsmcDownloadKind::DirectArchive { .. })
    ));

    // 2. CurseForge 跳转链接（如僵尸启示录）
    let mut cf_ver: ModrinthVersion = serde_json::from_value(json!({
        "id": "v_zombie",
        "project_id": "zombiecraft",
        "version_number": "1.0",
        "files": [{
            "hashes": {},
            "url": "https://www.curseforge.com/minecraft/modpacks/zombiecraft-apocalypse/download/7885976",
            "filename": "",
            "primary": false,
            "size": 0
        }]
    }))
    .unwrap();
    tag_bbsmc_version(&mut cf_ver, "zombiecraft-apocalypse", "modpack");
    assert!(cf_ver.third_party_download_allowed);
    assert!(matches!(
        classify_bbsmc_version(&cf_ver, |_| true),
        Some(BbsmcDownloadKind::CurseForgeRedirect {
            file_id: 7885976,
            ..
        })
    ));

    // 3. 网盘外部链接（如香草纪元 / 乌托邦探险之旅的夸克网盘）
    let mut pan_ver: ModrinthVersion = serde_json::from_value(json!({
        "id": "v_vefc",
        "project_id": "e11vzqXl",
        "version_number": "Release2.7.1",
        "files": [{
            "hashes": {},
            "url": "https://pan.quark.cn/s/9fa3b21912c8",
            "filename": "",
            "primary": false,
            "size": 0
        }]
    }))
    .unwrap();
    tag_bbsmc_version(&mut pan_ver, "vefc", "modpack");
    assert!(!pan_ver.third_party_download_allowed);
    assert_eq!(
        pan_ver.website_url.as_deref(),
        Some("https://pan.quark.cn/s/9fa3b21912c8")
    );
    assert!(matches!(
        classify_bbsmc_version(&pan_ver, |_| true),
        Some(BbsmcDownloadKind::ExternalPage { .. })
    ));
}

#[test]
fn mcmod_html_parser_extracts_titles_kinds_ids_and_prioritizes_modpacks() {
    let html = r#"
    <div class="result-list">
      <div class="result-item">
        <div class="head"><a href="//www.mcmod.cn/post/999.html">攻略帖 &amp; 讨论</a></div>
        <div class="body">普通玩家帖子</div>
      </div>
      <div class="result-item">
        <div class="head"><a href="//www.mcmod.cn/modpack/581.html">[VEFC] <em>香草纪元</em>：食旅纪行 (VanillaEra: FaresChron)</a></div>
        <div class="body">以<em>原版</em>风格与农夫乐事为核心的整合包。</div>
      </div>
      <div class="result-item">
        <div class="head"><a href="https://www.mcmod.cn/class/2021.html">[Create] 机械动力 (Create)</a></div>
        <div class="body">美学科技模组。</div>
      </div>
    </div>
    "#;
    let hits = parse_mcmod_search_html(html, 10);
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].kind, "modpack");
    assert_eq!(hits[0].mcmod_id, Some(581));
    assert_eq!(
        hits[0].title,
        "[VEFC] 香草纪元：食旅纪行 (VanillaEra: FaresChron)"
    );
    assert_eq!(hits[0].url, "https://www.mcmod.cn/modpack/581.html");
    assert!(hits[0].snippet.contains("原版风格"));
    assert_eq!(hits[1].kind, "mod");
    assert_eq!(hits[1].mcmod_id, Some(2021));
    assert_eq!(hits[2].kind, "post");
    assert_eq!(hits[2].title, "攻略帖 & 讨论");
}

#[tokio::test]
async fn mcim_anonymous_curseforge_and_bbsmc_aggregate_work_without_api_key() {
    let cf_app = Router::new()
        .route(
            "/v1/mods/search",
            get(|headers: HeaderMap| async move {
                // 零密钥 MCIM 镜像绝不发送 x-api-key 头
                assert!(headers.get("x-api-key").is_none());
                (
                    StatusCode::OK,
                    Json(json!({
                        "data": [{
                            "id": 490660,
                            "slug": "deceasedcraft",
                            "name": "DeceasedCraft - Modern Zombie Apocalypse",
                            "summary": "Zombie apocalypse modpack",
                            "classId": 4471,
                            "downloadCount": 10200000,
                            "latestFilesIndexes": [{ "gameVersion": "1.18.2" }]
                        }],
                        "pagination": { "index": 0, "pageSize": 20, "totalCount": 1 }
                    })),
                )
            }),
        )
        .route(
            "/v1/mods/files",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert!(headers.get("x-api-key").is_none());
                let ids = body["fileIds"].as_array().cloned().unwrap_or_default();
                let data: Vec<Value> = ids
                    .into_iter()
                    .filter_map(|v| v.as_u64())
                    .map(|fid| {
                        json!({
                            "id": fid,
                            "modId": 490660,
                            "fileName": "deceasedcraft.zip",
                            "fileLength": 2048,
                            "downloadUrl": "https://edge.forgecdn.net/files/4906/60/deceasedcraft.zip",
                            "hashes": [{ "algo": 1, "value": "0123456789abcdef0123456789abcdef01234567" }],
                            "isAvailable": true
                        })
                    })
                    .collect();
                Json(json!({ "data": data }))
            }),
        );

    let mr_app = Router::new().route(
        "/v2/search",
        get(|| async { Json(json!({ "hits": [], "total_hits": 0 })) }),
    );
    let bbsmc_app = Router::new().route(
        "/v2/search",
        get(|| async {
            Json(json!({
                "hits": [{
                    "project_id": "e11vzqXl",
                    "slug": "vefc",
                    "title": "香草纪元:食旅纪行 - VanillaEra:FaresChron",
                    "description": "国内原版拓展整合包",
                    "project_type": "modpack",
                    "downloads": 1416949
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
    let bbs_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bbs_addr = bbs_listener.local_addr().unwrap();
    let bbs_srv = tokio::spawn(async move {
        let _ = axum::serve(bbs_listener, bbsmc_app).await;
    });

    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("app.db")).unwrap();
    seed_builtin_zh_index(&db).unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let mr = ModrinthClient::with_base_url(http.clone(), format!("http://{mr_addr}/v2"));
    let cf =
        CurseForgeClient::with_base_url_anonymous(http.clone(), format!("http://{cf_addr}/v1"));
    let bbsmc = ModrinthClient::with_base_url(http, format!("http://{bbs_addr}/v2"));
    assert!(cf.is_mirror());

    let files = cf
        .get_files_by_ids(&[7885976], CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file_id, 7885976);

    let out = search_content_aggregated_with_bbsmc(
        &db,
        &mr,
        Some(&cf),
        Some(&bbsmc),
        &ContentSearchRequest {
            query: "香草纪元".into(),
            project_type: Some("modpack".into()),
            ..Default::default()
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(out.curseforge_configured);
    assert_eq!(out.hits[0].source, "bbsmc");
    assert_eq!(out.hits[0].project_id, "bbsmc:e11vzqXl");
    assert!(out.hits[0].title.contains("香草纪元"));
    assert!(out
        .hits
        .iter()
        .any(|h| h.source == "curseforge" && h.project_id == "cf:490660"));

    cf_srv.abort();
    mr_srv.abort();
    bbs_srv.abort();
}

#[tokio::test]
async fn scan_downloads_returns_tilde_paths_and_import_url_rejects_html_and_imports_mrpack() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let temp = tempfile::tempdir().unwrap();
    let fake_home = temp.path().join("home");
    let dl_dir = fake_home.join("Downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();

    // 写入合法 .mrpack
    let mrpack_bytes = {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            zip.start_file("modrinth.index.json", SimpleFileOptions::default())
                .unwrap();
            let index = json!({
                "formatVersion": 1,
                "game": "minecraft",
                "versionId": "1.0.0",
                "name": "测试香草包",
                "files": [],
                "dependencies": {
                    "minecraft": "1.20.1",
                    "fabric-loader": "0.16.5"
                }
            });
            zip.write_all(index.to_string().as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        cursor.into_inner()
    };
    std::fs::write(dl_dir.join("VEFC-Test.mrpack"), &mrpack_bytes).unwrap();
    std::fs::write(dl_dir.join("notes.txt"), b"ignore me").unwrap();

    let scanned = crate::commands::scan_download_dirs(&fake_home, Some("vefc"), false, 10).unwrap();
    assert_eq!(scanned["count"], 1);
    assert_eq!(
        scanned["files"][0]["archive_path"].as_str(),
        Some("~/Downloads/VEFC-Test.mrpack")
    );
    assert_eq!(scanned["files"][0]["is_modpack"], true);
    assert_eq!(scanned["files"][0]["preview"]["name"], "测试香草包");

    // 校验 system.open_url 仅放行干净 HTTPS
    assert!(crate::commands::validate_browser_open_url("https://pan.quark.cn/s/abc123").is_ok());
    assert!(crate::commands::validate_browser_open_url("file:///etc/passwd").is_err());
    assert!(crate::commands::validate_browser_open_url("javascript:alert(1)").is_err());
    assert!(crate::commands::validate_browser_open_url("http://example.com").is_err());

    // 启动本地测试 HTTP 端：/html 返回网盘 HTML 页，/pack.mrpack 返回合法 mrpack
    let bytes_for_srv = mrpack_bytes.clone();
    let app = Router::new()
        .route(
            "/html",
            get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<html><body>Quark Pan Share</body></html>",
                )
            }),
        )
        .route(
            "/pack.mrpack",
            get(move || {
                let body = bytes_for_srv.clone();
                async move {
                    (
                        [(axum::http::header::CONTENT_TYPE, "application/zip")],
                        body,
                    )
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let paths = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    let core = AppCore::open(paths).unwrap();
    let dispatcher = CommandDispatcher::new(core, DispatchChannel::DesktopUi);

    // HTML 链接应被清晰拒绝并给出 system.open_url 指引
    let html_err = dispatcher
        .dispatch(
            CallRequest {
                command: "instance.import_url".into(),
                params: json!({ "url": format!("http://{addr}/html"), "install_core": false }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(html_err
        .hint
        .as_deref()
        .unwrap_or("")
        .contains("system.open_url"));

    // 合法直链 .mrpack 应自动新建版本成功
    let imported = dispatcher
        .dispatch(
            CallRequest {
                command: "instance.import_url".into(),
                params: json!({
                    "url": format!("http://{addr}/pack.mrpack"),
                    "install_core": false
                }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(imported["name"], "测试香草包");
    assert_eq!(imported["mc_version"], "1.20.1");
    assert_eq!(imported["loader"], "fabric");

    srv.abort();
}
