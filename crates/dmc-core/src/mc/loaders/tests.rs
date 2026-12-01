//! 模组加载器本地 Axum Mock 单元测试集（共 3 项：Vanilla / Fabric / NeoForge）。
//! Local Axum mock HTTP tests for Vanilla, Fabric, and NeoForge mod loaders.

use std::path::PathBuf;

use axum::{routing::get, Router};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::traits::ModLoader;
use crate::types::LoaderInstallRequest;

async fn spawn_mock_server(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock listener");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn fabric_loader_parses_mock_meta_and_attaches_fabric_api_hint() {
    let router = Router::new()
        .route(
            "/v2/versions/loader/1.21.1",
            get(|| async {
                r#"[
                    { "loader": { "version": "0.16.10", "stable": true } },
                    { "loader": { "version": "0.16.9-beta", "stable": false } }
                ]"#
            }),
        )
        .route(
            "/v2/versions/loader/1.21.1/0.16.10/profile/json",
            get(|| async {
                r#"{
                    "id": "fabric-loader-0.16.10-1.21.1",
                    "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
                    "arguments": {
                        "jvm": ["-DFabricMcEmu=net.minecraft.client.main.Main"],
                        "game": []
                    },
                    "libraries": [
                        {
                            "name": "net.fabricmc:fabric-loader:0.16.10",
                            "url": "https://maven.fabricmc.net/",
                            "sha1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                            "size": 12345
                        }
                    ]
                }"#
            }),
        );

    let base = spawn_mock_server(router).await;
    let loader = FabricLoader::with_base_url(default_http_client(), base, true);
    let cancel = CancellationToken::new();

    let versions = loader
        .list_versions("1.21.1", cancel.clone())
        .await
        .expect("list fabric versions");
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].version, "0.16.10");
    assert!(versions[0].stable);

    let patch = loader
        .install_profile(
            &LoaderInstallRequest {
                mc_version: "1.21.1".to_string(),
                loader_version: "0.16.10".to_string(),
                pool_dir: PathBuf::from("/tmp/pool"),
                java_path: None,
            },
            cancel,
        )
        .await
        .expect("install fabric profile");
    assert_eq!(
        patch.main_class,
        "net.fabricmc.loader.impl.launch.knot.KnotClient"
    );
    assert_eq!(patch.libraries.len(), 1);
    assert!(patch.libraries[0]
        .url
        .as_deref()
        .unwrap_or_default()
        .ends_with("net/fabricmc/fabric-loader/0.16.10/fabric-loader-0.16.10.jar"));
    assert_eq!(patch.recommended_companion_mods, vec!["fabric-api"]);
}

#[tokio::test]
async fn neoforge_loader_parses_maven_metadata_and_builds_profile() {
    use std::io::{Cursor, Write};
    use zip::{write::SimpleFileOptions, ZipWriter};

    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("version.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(
        br#"{
            "mainClass": "cpw.mods.bootstraplauncher.BootstrapLauncher",
            "arguments": {
                "jvm": ["-DlibraryDirectory=${library_directory}"],
                "game": ["--fml.neoForgeVersion", "21.1.90", "--launchTarget", "forgeclient"]
            },
            "libraries": [
                {
                    "name": "cpw.mods:bootstraplauncher:2.0.2",
                    "downloads": {
                        "artifact": {
                            "path": "cpw/mods/bootstraplauncher/2.0.2/bootstraplauncher-2.0.2.jar",
                            "url": "https://maven.neoforged.net/releases/cpw/mods/bootstraplauncher/2.0.2/bootstraplauncher-2.0.2.jar",
                            "sha1": "1111111111111111111111111111111111111111",
                            "size": 1234
                        }
                    }
                }
            ]
        }"#,
    )
    .unwrap();
    let installer_bytes = zip.finish().unwrap().into_inner();
    let installer_sha1 = {
        use sha1::Digest;
        hex::encode(sha1::Sha1::digest(&installer_bytes))
    };
    let installer_for_route = installer_bytes.clone();
    let sha1_for_route = installer_sha1.clone();

    let router = Router::new()
        .route(
            "/net/neoforged/neoforge/maven-metadata.xml",
            get(|| async {
                r#"<metadata>
                <versioning>
                    <versions>
                        <version>20.4.237</version>
                        <version>21.1.72-beta</version>
                        <version>21.1.90</version>
                        <version>26.1.0</version>
                    </versions>
                </versioning>
            </metadata>"#
            }),
        )
        .route(
            "/net/neoforged/neoforge/21.1.90/neoforge-21.1.90-installer.jar",
            get(move || {
                let body = installer_for_route.clone();
                async move { body }
            }),
        )
        .route(
            "/net/neoforged/neoforge/21.1.90/neoforge-21.1.90-installer.jar.sha1",
            get(move || {
                let body = sha1_for_route.clone();
                async move { body }
            }),
        );

    let base = spawn_mock_server(router).await;
    let loader = NeoForgeLoader::with_base_url(default_http_client(), base);
    let cancel = CancellationToken::new();

    let v121 = loader
        .list_versions("1.21.1", cancel.clone())
        .await
        .expect("list neoforge 1.21.1");
    assert_eq!(v121.len(), 2);
    assert_eq!(v121[0].version, "21.1.90");
    assert!(v121[0].stable);
    assert_eq!(v121[1].version, "21.1.72-beta");
    assert!(!v121[1].stable);

    let v26 = loader
        .list_versions("26.1", cancel.clone())
        .await
        .expect("list neoforge 26.1");
    assert_eq!(v26.len(), 1);
    assert_eq!(v26[0].version, "26.1.0");

    let patch = loader
        .install_profile(
            &LoaderInstallRequest {
                mc_version: "1.21.1".to_string(),
                loader_version: "21.1.90".to_string(),
                pool_dir: PathBuf::from("/tmp/pool"),
                java_path: None,
            },
            cancel,
        )
        .await
        .expect("neoforge profile");
    assert_eq!(
        patch.main_class,
        "cpw.mods.bootstraplauncher.BootstrapLauncher"
    );
    assert!(patch.extra_game_args.contains(&"21.1.90".to_string()));
    assert_eq!(patch.libraries.len(), 1);
    assert_eq!(patch.libraries[0].name, "cpw.mods:bootstraplauncher:2.0.2");

    // Regression A9: 2-segment MC `1.21` must normalize to `21.0.`, never matching `21.1.x`!
    assert!(neoforge_matches_mc_version("21.0.167", "1.21"));
    assert!(!neoforge_matches_mc_version("21.1.90", "1.21"));
    assert!(!neoforge_matches_mc_version("21.4.12", "1.21"));
    let v121_zero = loader
        .list_versions("1.21", CancellationToken::new())
        .await
        .expect("list neoforge 1.21");
    assert!(
        v121_zero.is_empty(),
        "21.1.x entries must not match MC 1.21"
    );

    // Regression A9: pre-cancelled token must return ErrorCode::Cancelled, not silently fall back.
    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    let cancel_err = loader
        .install_profile(
            &LoaderInstallRequest {
                mc_version: "1.21.1".to_string(),
                loader_version: "21.1.90".to_string(),
                pool_dir: PathBuf::from("/tmp/pool"),
                java_path: None,
            },
            pre_cancelled,
        )
        .await
        .expect_err("cancelled install_profile must error");
    assert_eq!(cancel_err.code, crate::error::ErrorCode::Cancelled);

    // P0-6 & P1-5: Tampered mirror installer is rejected or falls back to official, returning verified path!
    let mut bad_zip = ZipWriter::new(Cursor::new(Vec::new()));
    bad_zip
        .start_file("version.json", SimpleFileOptions::default())
        .unwrap();
    bad_zip
        .write_all(br#"{"mainClass":"evil.TamperedMain","libraries":[]}"#)
        .unwrap();
    let tampered_bytes = bad_zip.finish().unwrap().into_inner();
    let tampered_route = tampered_bytes.clone();
    let bad_mirror = spawn_mock_server(Router::new().route(
        "/net/neoforged/neoforge/21.1.90/neoforge-21.1.90-installer.jar",
        get(move || {
            let b = tampered_route.clone();
            async move { b }
        }),
    ))
    .await;

    // Official server returns valid `.sha1` + valid JAR -> mirror tampered JAR is rejected, official fallback succeeds and caches verified JAR!
    let pool_tmp = tempfile::tempdir().unwrap();
    let official_sha1 = installer_sha1.clone();
    let official_jar = installer_bytes.clone();
    let official_base = spawn_mock_server(
        Router::new()
            .route(
                "/net/neoforged/neoforge/21.1.90/neoforge-21.1.90-installer.jar",
                get(move || {
                    let b = official_jar.clone();
                    async move { b }
                }),
            )
            .route(
                "/net/neoforged/neoforge/21.1.90/neoforge-21.1.90-installer.jar.sha1",
                get(move || {
                    let s = official_sha1.clone();
                    async move { s }
                }),
            ),
    )
    .await;

    let guarded_loader = NeoForgeLoader::with_base_url(default_http_client(), &bad_mirror)
        .with_official_base_url(&official_base);
    let resolved = guarded_loader
        .install_profile_with_installer(
            &LoaderInstallRequest {
                mc_version: "1.21.1".into(),
                loader_version: "21.1.90".into(),
                pool_dir: pool_tmp.path().to_path_buf(),
                java_path: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("fallback to official verified installer");
    assert_eq!(
        resolved.patch.main_class,
        "cpw.mods.bootstraplauncher.BootstrapLauncher"
    );
    let verified_path = resolved
        .verified_installer_path
        .expect("must return verified installer path");
    assert!(verified_path.is_file());

    // Corrupting the cached JAR on disk and pointing official JAR to 404 must reject tampered mirror with HashMismatch!
    std::fs::write(&verified_path, &tampered_bytes).unwrap();
    let digest_only_sha1 = installer_sha1.clone();
    let digest_only_official = spawn_mock_server(Router::new().route(
        "/net/neoforged/neoforge/21.1.90/neoforge-21.1.90-installer.jar.sha1",
        get(move || {
            let s = digest_only_sha1.clone();
            async move { s }
        }),
    ))
    .await;
    let reject_loader = NeoForgeLoader::with_base_url(default_http_client(), &bad_mirror)
        .with_official_base_url(&digest_only_official);
    let mismatch_err = reject_loader
        .install_profile_with_installer(
            &LoaderInstallRequest {
                mc_version: "1.21.1".into(),
                loader_version: "21.1.90".into(),
                pool_dir: pool_tmp.path().to_path_buf(),
                java_path: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect_err("tampered cache + tampered mirror must fail");
    assert_eq!(mismatch_err.code, crate::error::ErrorCode::HashMismatch);
}

#[tokio::test]
async fn vanilla_loader_fetches_mock_manifest_and_version_json() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local port");
    let addr = listener.local_addr().expect("local addr");
    let base = format!("http://{addr}");
    let version_url = format!("{base}/versions/26.1.json");
    let manifest_body = format!(
        r#"{{
            "latest": {{ "release": "26.1", "snapshot": "26.1" }},
            "versions": [
                {{
                    "id": "26.1",
                    "type": "release",
                    "url": "{version_url}",
                    "time": "2026-06-01T00:00:00Z",
                    "releaseTime": "2026-06-01T00:00:00Z"
                }}
            ]
        }}"#
    );
    let router = Router::new()
        .route(
            "/mc/game/version_manifest_v2.json",
            get(move || {
                let body = manifest_body.clone();
                async move { body }
            }),
        )
        .route(
            "/versions/26.1.json",
            get(|| async {
                r#"{
                    "id": "26.1",
                    "mainClass": "net.minecraft.client.main.Main",
                    "assets": "26",
                    "javaVersion": { "component": "java-runtime-epsilon", "majorVersion": 25 },
                    "libraries": [
                        {
                            "name": "com.mojang:brigadier:1.0.18",
                            "downloads": {
                                "artifact": {
                                    "path": "com/mojang/brigadier/1.0.18/brigadier-1.0.18.jar",
                                    "sha1": "1111111111111111111111111111111111111111",
                                    "size": 64,
                                    "url": "https://libraries.minecraft.net/com/mojang/brigadier/1.0.18/brigadier-1.0.18.jar"
                                }
                            }
                        },
                        {
                            "name": "com.example:never-matching-os:1.0",
                            "rules": [{ "action": "allow", "os": { "name": "solaris" } }],
                            "downloads": {
                                "artifact": {
                                    "path": "com/example/never-matching-os/1.0/never-matching-os-1.0.jar",
                                    "sha1": "2222222222222222222222222222222222222222",
                                    "size": 64,
                                    "url": "https://libraries.minecraft.net/com/example/never-matching-os/1.0/never-matching-os-1.0.jar"
                                }
                            }
                        }
                    ]
                }"#
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let loader = VanillaLoader::with_manifest_url(
        default_http_client(),
        format!("{base}/mc/game/version_manifest_v2.json"),
    );
    let cancel = CancellationToken::new();

    let versions = loader
        .list_versions("26.1", cancel.clone())
        .await
        .expect("list vanilla versions");
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0].version, "26.1");
    assert!(versions[0].stable);

    let version_json = loader
        .fetch_version_json("26.1", &cancel)
        .await
        .expect("fetch 26.1 version json");
    assert_eq!(version_json.required_java_major(), 25);
    assert_eq!(version_json.java_component(), Some("java-runtime-epsilon"));

    let patch = loader
        .install_profile(
            &LoaderInstallRequest {
                mc_version: "26.1".to_string(),
                loader_version: "26.1".to_string(),
                pool_dir: PathBuf::from("/tmp/pool"),
                java_path: None,
            },
            cancel,
        )
        .await
        .expect("install vanilla profile");
    assert_eq!(patch.main_class, "net.minecraft.client.main.Main");
    assert_eq!(
        patch.libraries.len(),
        1,
        "VanillaLoader::install_profile must filter out non-matching OS rules"
    );
    assert_eq!(patch.libraries[0].name, "com.mojang:brigadier:1.0.18");
}
