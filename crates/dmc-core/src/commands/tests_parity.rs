//! 7 项启动器核心对齐能力（本地文件导入、外部 `.minecraft` 迁移、SHA-1 校验修复、桌面快捷方式、
//! 自更新检查与 SemVer、离线自定义皮肤 PNG）的离线契约与安全门禁测试。

use std::cmp::Ordering;
use std::sync::{Arc, Mutex};

use axum::{routing::get, Json, Router};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use serde_json::json;
use sha1::{Digest as Sha1Digest, Sha1};
use tokio::net::TcpListener;

use super::handlers_shortcut::{build_shortcut_script, sanitize_shortcut_name, ShortcutPlatform};
use super::handlers_update::{compare_semver, parse_update_feed, resolve_feed_url};
use super::{call, create, fixture, Approval};
use crate::commands::{export_command_schemas, CommandDispatcher, DispatchChannel, L3Decision};
use crate::mc::SharedPool;
use crate::ErrorCode;

const PARITY_COMMANDS: &[&str] = &[
    "app.check_update",
    "content.import_local",
    "instance.create_shortcut",
    "instance.import_external_mc",
    "instance.scan_external_mc",
    "mc.verify_instance",
];

#[test]
fn parity_commands_are_registered_and_deterministic_in_schema() {
    let all = export_command_schemas(None).unwrap();
    let encoded = serde_json::to_vec(&all).unwrap();
    assert_eq!(
        encoded,
        serde_json::to_vec(&export_command_schemas(None).unwrap()).unwrap()
    );
    for cmd in PARITY_COMMANDS {
        assert!(all.contains_key(*cmd), "missing schema for {cmd}");
        let single = export_command_schemas(Some(cmd)).unwrap();
        assert_eq!(single[*cmd], all[*cmd]);
    }
    // Verify offline skin_url & config update_feed_url are present in schemas.
    assert!(all["auth.create_offline"]["params_schema"]["properties"]
        .get("skin_url")
        .is_some());
    assert!(all["config.update"]["params_schema"]["properties"]
        .get("update_feed_url")
        .is_some());
}

#[tokio::test]
async fn local_content_import_enforces_l3_snapshots_trash_and_security_guards() {
    let (tmp, cli) = fixture(DispatchChannel::OfflineCli);
    create(&cli).await;
    let core = cli.core().clone();

    let src_dir = tmp.path().join("drops");
    std::fs::create_dir_all(&src_dir).unwrap();
    let mod_v1 = src_dir.join("sodium.jar");
    let readme = src_dir.join("notes.txt");
    let pack_zip = src_dir.join("faithful.zip");
    std::fs::write(&mod_v1, b"PK\x03\x04mod-v1").unwrap();
    std::fs::write(&readme, b"hello").unwrap();
    std::fs::write(&pack_zip, b"PK\x03\x04pack").unwrap();

    // 1. Offline CLI must fail L3 with GuiNotConnected.
    assert_eq!(
        call(
            &cli,
            "content.import_local",
            json!({ "instance_id": "sample", "kind": "mods", "paths": [&mod_v1] }),
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::GuiNotConnected
    );

    let approval = Arc::new(Approval {
        decision: L3Decision::Approved,
        requests: Mutex::new(Vec::new()),
    });
    let desktop = CommandDispatcher::new(core.clone(), DispatchChannel::DesktopUi)
        .with_l3_approval_handler(approval.clone());

    // 2. First import: imports .jar, skips wrong extension .txt, bumps mutation_rev -> 1.
    let first = call(
        &desktop,
        "content.import_local",
        json!({ "instance_id": "sample", "kind": "mods", "paths": [&mod_v1, &readme] }),
    )
    .await
    .unwrap();
    assert_eq!(first["imported"], json!(["sodium.jar"]));
    assert_eq!(first["replaced"], json!([]));
    assert_eq!(first["skipped"], json!(["notes.txt"]));
    assert_eq!(first["mutation_rev"], 1);
    assert_eq!(approval.requests.lock().unwrap().len(), 1);

    // 3. Re-importing identical file is skipped without bumping mutation_rev.
    let dup = call(
        &desktop,
        "content.import_local",
        json!({ "instance_id": "sample", "kind": "mods", "paths": [&mod_v1] }),
    )
    .await
    .unwrap();
    assert_eq!(dup["imported"], json!([]));
    assert_eq!(dup["replaced"], json!([]));
    assert_eq!(dup["skipped"], json!(["sodium.jar"]));
    assert_eq!(dup["mutation_rev"], 1);

    // 4. Replacing existing mod moves old file to trash/blobs/ and bumps mutation_rev -> 2.
    std::fs::write(&mod_v1, b"PK\x03\x04mod-v2-updated").unwrap();
    let replaced = call(
        &desktop,
        "content.import_local",
        json!({ "instance_id": "sample", "kind": "mods", "paths": [&mod_v1] }),
    )
    .await
    .unwrap();
    assert_eq!(replaced["replaced"], json!(["sodium.jar"]));
    assert_eq!(replaced["mutation_rev"], 2);
    assert!(!core.db().unwrap().list_trash_entries().unwrap().is_empty());
    assert!(!core
        .list_instance_snapshots("sample")
        .await
        .unwrap()
        .is_empty());

    // 5. Resource pack .zip import succeeds.
    let rp = call(
        &desktop,
        "content.import_local",
        json!({ "instance_id": "sample", "kind": "resource_packs", "paths": [&pack_zip] }),
    )
    .await
    .unwrap();
    assert_eq!(rp["imported"], json!(["faithful.zip"]));
    assert!(core
        .instance_dir("sample")
        .unwrap()
        .join("resourcepacks/faithful.zip")
        .is_file());

    // 6. Rejects directory (non-file) and symlink.
    assert_eq!(
        call(
            &desktop,
            "content.import_local",
            json!({ "instance_id": "sample", "kind": "mods", "paths": [&src_dir] }),
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::InvalidParams
    );
    #[cfg(unix)]
    {
        let link = src_dir.join("sym.jar");
        std::os::unix::fs::symlink(&mod_v1, &link).unwrap();
        assert_eq!(
            call(
                &desktop,
                "content.import_local",
                json!({ "instance_id": "sample", "kind": "mods", "paths": [&link] }),
            )
            .await
            .unwrap_err()
            .code,
            ErrorCode::SandboxViolation
        );
    }

    // 7. Rejects write when active run exists for instance.
    core.db()
        .unwrap()
        .insert_run_starting("run_busy_test", "sample", None)
        .unwrap();
    let other_mod = src_dir.join("iris.jar");
    std::fs::write(&other_mod, b"PK\x03\x04iris").unwrap();
    assert_eq!(
        call(
            &desktop,
            "content.import_local",
            json!({ "instance_id": "sample", "kind": "mods", "paths": [&other_mod] }),
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::InstanceBusy
    );
}

#[tokio::test]
async fn external_mc_scan_and_import_enforce_l3_and_create_instance() {
    let (tmp, cli) = fixture(DispatchChannel::OfflineCli);
    let core = cli.core().clone();
    let mc = tmp.path().join(".minecraft");
    let ver = mc.join("versions/MyFabric");
    std::fs::create_dir_all(ver.join("mods")).unwrap();
    std::fs::write(ver.join("mods/fabric-api.jar"), b"api").unwrap();
    std::fs::write(ver.join("options.txt"), b"lang:zh_cn\n").unwrap();
    std::fs::write(
        ver.join("MyFabric.json"),
        serde_json::to_vec(&json!({
            "id": "MyFabric",
            "inheritsFrom": "1.21.1",
            "libraries": [{ "name": "net.fabricmc:fabric-loader:0.16.10" }]
        }))
        .unwrap(),
    )
    .unwrap();

    // Offline CLI must fail L3 for both scan and import.
    assert_eq!(
        call(&cli, "instance.scan_external_mc", json!({ "mc_dir": &mc }))
            .await
            .unwrap_err()
            .code,
        ErrorCode::GuiNotConnected
    );
    assert_eq!(
        call(
            &cli,
            "instance.import_external_mc",
            json!({ "mc_dir": &mc, "version_id": "MyFabric", "install_core": false }),
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::GuiNotConnected
    );

    let approval = Arc::new(Approval {
        decision: L3Decision::Approved,
        requests: Mutex::new(Vec::new()),
    });
    let desktop = CommandDispatcher::new(core.clone(), DispatchChannel::DesktopUi)
        .with_l3_approval_handler(approval.clone());
    let scan = call(
        &desktop,
        "instance.scan_external_mc",
        json!({ "mc_dir": &mc }),
    )
    .await
    .unwrap();
    assert_eq!(scan["versions"].as_array().unwrap().len(), 1);
    assert_eq!(scan["versions"][0]["loader"], "fabric");
    assert_eq!(scan["versions"][0]["isolated"], true);
    assert_eq!(approval.requests.lock().unwrap().len(), 1);
    let imported = call(
        &desktop,
        "instance.import_external_mc",
        json!({
            "mc_dir": &mc,
            "version_id": "MyFabric",
            "name": "从 PCL 迁移",
            "include_saves": false,
            "install_core": false
        }),
    )
    .await
    .unwrap();
    assert_eq!(imported["name"], "从 PCL 迁移");
    assert_eq!(imported["mc_version"], "1.21.1");
    assert_eq!(imported["loader"], "fabric");
    assert_eq!(imported["loader_version"], "0.16.10");
    assert_eq!(imported["copied_files"], 2);
    assert_eq!(imported["downloaded_core_files"], 0);
    let inst_id = imported["instance_id"].as_str().unwrap();
    assert!(core
        .instance_dir(inst_id)
        .unwrap()
        .join("mods/fabric-api.jar")
        .is_file());
}

#[tokio::test]
async fn mc_verify_instance_detects_corrupted_sha1_and_repairs_from_source() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;

    let good_jar = b"VALID_CLIENT_JAR_PAYLOAD_1234567890".to_vec();
    let bad_jar = b"CORRUPTED_JAR_WITH_EXACT_SAME_SIZE!".to_vec();
    assert_eq!(good_jar.len(), bad_jar.len());
    let good_sha1 = hex::encode(Sha1::digest(&good_jar));

    let payload = good_jar.clone();
    let app = Router::new().route("/client.jar", get(move || async move { payload.clone() }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/client.jar", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let pool = SharedPool::from_data_root(&dispatcher.core().paths().unwrap().data_root);
    let vjson = pool.version_json_path("1.21.1").unwrap();
    std::fs::create_dir_all(vjson.parent().unwrap()).unwrap();
    std::fs::write(
        &vjson,
        serde_json::to_vec(&json!({
            "id": "1.21.1",
            "mainClass": "net.minecraft.client.main.Main",
            "javaVersion": { "component": "java-runtime-delta", "majorVersion": 21 },
            "downloads": {
                "client": {
                    "url": url,
                    "sha1": good_sha1,
                    "size": good_jar.len()
                }
            },
            "libraries": []
        }))
        .unwrap(),
    )
    .unwrap();

    // Plant corrupted client JAR of identical byte length!
    let client_path = pool.client_jar_path("1.21.1").unwrap();
    std::fs::create_dir_all(client_path.parent().unwrap()).unwrap();
    std::fs::write(&client_path, &bad_jar).unwrap();

    let repaired = call(
        &dispatcher,
        "mc.verify_instance",
        json!({ "instance_id": "sample", "download_assets": false }),
    )
    .await
    .unwrap();
    assert_eq!(repaired["instance_id"], "sample");
    assert_eq!(repaired["verified_ok"], true);
    assert_eq!(repaired["repaired_files"], 1);
    assert_eq!(repaired["repaired_bytes"], good_jar.len() as u64);
    assert_eq!(repaired["required_java_major"], 21);
    assert_eq!(std::fs::read(&client_path).unwrap(), good_jar);

    // Second verify should find 0 files needing repair.
    let clean = call(
        &dispatcher,
        "mc.verify_instance",
        json!({ "instance_id": "sample", "download_assets": false }),
    )
    .await
    .unwrap();
    assert_eq!(clean["verified_ok"], true);
    assert_eq!(clean["repaired_files"], 0);
    server.abort();
}

#[tokio::test]
async fn create_shortcut_enforces_l3_sanitizes_name_and_generates_safe_scripts() {
    assert_eq!(
        sanitize_shortcut_name("My/Pack:v1*\n", "id1"),
        "My_Pack_v1_"
    );
    assert_eq!(sanitize_shortcut_name("CON", "fallback_id"), "fallback_id");
    assert_eq!(
        sanitize_shortcut_name("   ...  ", "fallback_id"),
        "fallback_id"
    );

    let mac = build_shortcut_script(ShortcutPlatform::MacOs, "Demo", "inst_1").unwrap();
    assert!(mac.starts_with("#!/bin/sh\n"));
    assert!(mac.contains("exec dmc launch 'inst_1'"));

    let win = build_shortcut_script(ShortcutPlatform::Windows, "Demo", "inst_1").unwrap();
    assert!(win.contains("dmc launch \"inst_1\""));

    let linux = build_shortcut_script(ShortcutPlatform::Linux, "Demo\nEvil", "inst_1").unwrap();
    assert!(linux.contains("[Desktop Entry]"));
    assert!(linux.contains("Name=DemoEvil"));
    assert!(linux.contains("Exec=dmc launch 'inst_1'"));

    let (tmp, cli) = fixture(DispatchChannel::OfflineCli);
    create(&cli).await;
    let out_dir = tmp.path().join("desktop");
    std::fs::create_dir_all(&out_dir).unwrap();

    // Offline CLI fails L3
    assert_eq!(
        call(
            &cli,
            "instance.create_shortcut",
            json!({ "instance_id": "sample", "target_dir": &out_dir }),
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::GuiNotConnected
    );

    let approval = Arc::new(Approval {
        decision: L3Decision::Approved,
        requests: Mutex::new(Vec::new()),
    });
    let desktop = CommandDispatcher::new(cli.core().clone(), DispatchChannel::DesktopUi)
        .with_l3_approval_handler(approval);
    let res = call(
        &desktop,
        "instance.create_shortcut",
        json!({ "instance_id": "sample", "target_dir": &out_dir }),
    )
    .await
    .unwrap();
    assert_eq!(res["instance_id"], "sample");
    assert_eq!(res["platform"], ShortcutPlatform::current().label());
    let shortcut_path = std::path::PathBuf::from(res["shortcut_path"].as_str().unwrap());
    assert!(shortcut_path.is_file());
    let text = std::fs::read_to_string(&shortcut_path).unwrap();
    assert!(text.contains("dmc launch"));
    assert!(text.contains("sample"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&shortcut_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
    }
}

#[tokio::test]
async fn update_feed_semver_custom_and_github_formats_and_config_validation() {
    assert_eq!(compare_semver("1.2.0", "1.1.9"), Some(Ordering::Greater));
    assert_eq!(
        compare_semver("v1.0.0", "1.0.0-rc.1"),
        Some(Ordering::Greater)
    );
    assert_eq!(
        compare_semver("1.0.0-alpha.2", "1.0.0-alpha.10"),
        Some(Ordering::Less)
    );
    assert_eq!(compare_semver("0.1.0", "0.1.0"), Some(Ordering::Equal));

    assert!(resolve_feed_url(Some("http://evil.example/latest.json"), None, None).is_err());
    assert!(resolve_feed_url(
        Some("https://user:pass@example.com/latest.json"),
        None,
        None
    )
    .is_err());
    assert!(resolve_feed_url(Some("http://127.0.0.1:8080/latest.json"), None, None).is_ok());

    let custom_json = serde_json::to_vec(&json!({
        "version": "9.9.0",
        "published_at": "2026-11-27T00:00:00Z",
        "changelog": "- Faster downloads",
        "assets": [
            { "platform": "macos", "arch": "aarch64", "url": "https://dl.example.com/dmc-mac-arm64.dmg", "sha256": "ABCDEF" }
        ]
    }))
    .unwrap();
    let parsed_custom = parse_update_feed(&custom_json, "0.1.0", "macos", "aarch64", true).unwrap();
    assert!(parsed_custom.update_available);
    assert_eq!(parsed_custom.latest_version, "9.9.0");
    assert_eq!(parsed_custom.source, "custom_feed");
    assert_eq!(parsed_custom.sha256.as_deref(), Some("abcdef"));
    assert!(parsed_custom.deferred_by_running_game);
    assert_eq!(
        parsed_custom.download_url.as_deref(),
        Some("https://dl.example.com/dmc-mac-arm64.dmg")
    );

    let gh_json = serde_json::to_vec(&json!({
        "tag_name": "v2.3.4",
        "body": "Release notes",
        "html_url": "https://github.com/MyNameIsZRN/DeepMcLauncher/releases/tag/v2.3.4",
        "published_at": "2026-11-27T12:00:00Z",
        "assets": [
            { "name": "DeepMinecraft_2.3.4_x64.msi", "browser_download_url": "https://github.com/example/win.msi", "digest": "sha256:112233" },
            { "name": "DeepMinecraft_2.3.4_aarch64.dmg", "browser_download_url": "https://github.com/example/mac.dmg", "digest": "sha256:445566" }
        ]
    }))
    .unwrap();
    let parsed_gh = parse_update_feed(&gh_json, "2.3.4", "windows", "x86_64", false).unwrap();
    assert!(!parsed_gh.update_available);
    assert_eq!(parsed_gh.source, "github_releases");
    assert_eq!(
        parsed_gh.download_url.as_deref(),
        Some("https://github.com/example/win.msi")
    );
    assert_eq!(parsed_gh.sha256.as_deref(), Some("112233"));

    // End-to-end app.check_update + config.update update_feed_url
    let app = Router::new().route(
        "/latest.json",
        get(|| async {
            Json(json!({
                "version": "99.0.0",
                "published_at": "2026-11-28T00:00:00Z",
                "changelog": "Major release",
                "assets": []
            }))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let feed_url = format!("http://{}/latest.json", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    assert_eq!(
        call(
            &dispatcher,
            "config.update",
            json!({ "update_feed_url": "http://insecure.example.com/feed.json" }),
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::InvalidParams
    );
    call(
        &dispatcher,
        "config.update",
        json!({ "update_feed_url": &feed_url }),
    )
    .await
    .unwrap();
    let checked = call(&dispatcher, "app.check_update", json!({}))
        .await
        .unwrap();
    assert_eq!(checked["latest_version"], "99.0.0");
    assert_eq!(checked["update_available"], true);
    assert_eq!(checked["deferred_by_running_game"], false);
    assert_eq!(checked["source"], "custom_feed");
    server.abort();
}

#[tokio::test]
async fn offline_account_validates_and_persists_custom_skin_png_data_url() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    let valid_png = format!(
        "data:image/png;base64,{}",
        BASE64_STANDARD.encode(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRskin")
    );
    let created = call(
        &dispatcher,
        "auth.create_offline",
        json!({ "username": "SkinSteve", "skin_url": &valid_png, "set_as_default": true }),
    )
    .await
    .unwrap();
    assert_eq!(created["skin_url"], valid_png);
    let listed = call(&dispatcher, "auth.list", json!({})).await.unwrap();
    assert_eq!(listed["accounts"][0]["skin_url"], valid_png);

    // Reject non-PNG data URL, bad magic, and oversized > 131_072 bytes.
    let bad_magic = format!(
        "data:image/png;base64,{}",
        BASE64_STANDARD.encode(b"NOTAPNG")
    );
    let mut big_png = Vec::with_capacity(131_080);
    big_png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    big_png.resize(131_073, 0);
    let oversized = format!("data:image/png;base64,{}", BASE64_STANDARD.encode(big_png));

    for bad in [
        "https://example.com/skin.png".to_owned(),
        "data:image/jpeg;base64,AAAA".to_owned(),
        "data:image/png;base64,!!!invalid!!!".to_owned(),
        bad_magic,
        oversized,
    ] {
        assert_eq!(
            call(
                &dispatcher,
                "auth.create_offline",
                json!({ "username": "BadSkin", "skin_url": bad }),
            )
            .await
            .unwrap_err()
            .code,
            ErrorCode::InvalidParams
        );
    }
}

#[tokio::test]
async fn path_utils_semver_edge_cases_bounded_update_body_and_external_import_rollback() {
    use super::path_utils::{expand_tilde, home_dir_fallback};
    use std::path::Path;

    // 1. Tilde expansion never lets `~//etc/passwd` replace home dir via Path::join.
    if let Some(home) = home_dir_fallback() {
        assert_eq!(expand_tilde(Path::new("~")).unwrap(), home);
        assert_eq!(
            expand_tilde(Path::new("~/Desktop/pack.mrpack")).unwrap(),
            home.join("Desktop/pack.mrpack")
        );
        assert_eq!(
            expand_tilde(Path::new("~//etc/passwd")).unwrap(),
            home.join("etc/passwd")
        );
    }

    // 2. SemVer 2.0.0 strict edge cases & arch matching preference.
    assert_eq!(
        compare_semver("1.0.0-beta.1", "1.0.0-beta.2"),
        Some(Ordering::Less)
    );
    assert_eq!(
        compare_semver("1.0.0-beta.1+build.1", "1.0.0-beta.1+build.99"),
        Some(Ordering::Equal)
    );
    assert_eq!(compare_semver("+1.0.0", "1.0.0"), None);
    assert_eq!(compare_semver("1.0.0-", "1.0.0"), None);
    assert_eq!(compare_semver("1.0.0-.1", "1.0.0"), None);
    assert_eq!(compare_semver("1.0.0-alpha..1", "1.0.0"), None);
    assert_eq!(compare_semver("1.0.0+", "1.0.0"), None);

    let custom_multi = serde_json::to_vec(&json!({
        "version": "2.0.0",
        "assets": [
            { "platform": "macos", "arch": "universal", "url": "https://dl.example.com/univ.dmg" },
            { "platform": "macos", "arch": "aarch64", "url": "https://dl.example.com/arm64.dmg" }
        ]
    }))
    .unwrap();
    let picked = parse_update_feed(&custom_multi, "1.0.0", "macos", "aarch64", false).unwrap();
    assert_eq!(
        picked.download_url.as_deref(),
        Some("https://dl.example.com/arm64.dmg")
    );

    let gh_wrong_arch = serde_json::to_vec(&json!({
        "tag_name": "v2.0.0",
        "assets": [
            { "name": "DeepMinecraft_2.0.0_arm64.msi", "browser_download_url": "https://github.com/example/arm64.msi" }
        ]
    }))
    .unwrap();
    let parsed_wrong =
        parse_update_feed(&gh_wrong_arch, "1.0.0", "windows", "x86_64", false).unwrap();
    assert!(parsed_wrong.download_url.is_none());

    // 3. Streaming chunked update feed > 2 MiB is rejected without buffering unbounded data.
    let app = Router::new().route(
        "/huge.json",
        get(|| async {
            let stream =
                futures_util::stream::iter((0..40).map(|_| {
                    Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![b'a'; 64 * 1024]))
                }));
            axum::response::Response::new(axum::body::Body::from_stream(stream))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let huge_url = format!("http://{}/huge.json", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let (tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    let oversized_err = call(
        &dispatcher,
        "app.check_update",
        json!({ "feed_url": huge_url }),
    )
    .await
    .unwrap_err();
    assert_eq!(oversized_err.code, ErrorCode::InvalidParams);
    server.abort();

    // 4. `instance.import_external_mc` rolls back half-created instance if core install fails!
    let core = dispatcher.core().clone();
    let mc = tmp.path().join(".minecraft_fail");
    let ver = mc.join("versions/FailPack");
    std::fs::create_dir_all(ver.join("mods")).unwrap();
    std::fs::write(ver.join("mods/demo.jar"), b"demo").unwrap();
    std::fs::write(
        ver.join("FailPack.json"),
        serde_json::to_vec(&json!({ "id": "FailPack", "inheritsFrom": "1.21.1" })).unwrap(),
    )
    .unwrap();
    // Disable all mirrors so `mc_install_instance_with_label` deterministically fails offline.
    core.set_mirror_enabled("bmclapi", false).await.unwrap();
    core.set_mirror_enabled("mojang", false).await.unwrap();
    let approval = Arc::new(Approval {
        decision: L3Decision::Approved,
        requests: Mutex::new(Vec::new()),
    });
    let desktop = CommandDispatcher::new(core.clone(), DispatchChannel::DesktopUi)
        .with_l3_approval_handler(approval);
    let err = call(
        &desktop,
        "instance.import_external_mc",
        json!({ "mc_dir": &mc, "version_id": "FailPack", "install_core": true }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::PausedNoMirror);
    assert!(
        core.list_instances().unwrap().is_empty(),
        "half-created instance must be cleaned up when core install fails"
    );
}
