//! 模组发布版本兼容性与下载后正式实例写锁内指纹检查。

use super::hashes::verify_spec_hashes;
use super::*;
use crate::commands::{CommandDispatcher, DispatchChannel};
use crate::content::search::modrinth::ModrinthVersion;
use crate::storage::{sha256_file_sync, FsPaths};
use crate::{AppCore, CallRequest, ErrorCode, LoaderKind};
use serde_json::json;
use sha2::Sha512;
use tokio_util::sync::CancellationToken;

#[test]
fn explicit_modrinth_version_must_match_loader_and_game_version() {
    let mut versions = [ModrinthVersion {
        id: "explicit".into(),
        project_id: "project".into(),
        version_number: "1.0".into(),
        date_published: String::new(),
        game_versions: vec!["1.21.1".into()],
        loaders: vec!["quilt".into()],
        files: Vec::new(),
        source: "modrinth".into(),
        third_party_download_allowed: true,
        website_url: None,
    }];
    let game = GameSpec {
        mc_version: "1.21.1".into(),
        loader: LoaderKind::Fabric,
        loader_version: "0.16.10".into(),
    };
    for (loader, mc_version) in [("quilt", "1.21.1"), ("fabric", "1.20.4")] {
        versions[0].loaders = vec![loader.into()];
        versions[0].game_versions = vec![mc_version.into()];
        let error = mod_download::select_version(&versions, Some("explicit"), &game).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams);
    }
    versions[0].game_versions = vec!["1.21.1".into()];
    assert!(mod_download::select_version(&versions, Some("explicit"), &game).is_ok());
}

#[tokio::test]
async fn mod_commit_rejects_config_drift_during_download() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let dispatcher = CommandDispatcher::new(
        AppCore::open(FsPaths::from_roots(tmp.path().join("app"), data.clone())).unwrap(),
        DispatchChannel::DesktopUi,
    );
    let call = CallRequest {
        command: "instance.create".into(),
        params: json!({"id": "test", "name": "Test", "mc_version": "1.21.1"}),
        confirm_token: None,
    };
    let cancel = CancellationToken::new();
    dispatcher
        .dispatch(call.clone(), cancel.clone())
        .await
        .unwrap();
    let ctx = Invocation {
        dispatcher: &dispatcher,
        request: &call,
        cancel,
        confirmed: false,
        session_id: None,
        call_id: None,
    };
    let p: InstallModParams = serde_json::from_value(json!({"instance_id": "test"})).unwrap();
    let before = load_target_env_async(&ctx, &data, &p.instance_id, None)
        .await
        .unwrap();
    let mut changed = dispatcher.core().load_instance(&p.instance_id).unwrap();
    changed.game.mc_version = "1.21.4".into();
    dispatcher.core().save_instance(&mut changed).await.unwrap();

    let downloaded = tmp.path().join("downloaded.jar");
    std::fs::write(&downloaded, b"test jar").unwrap();
    let spec = ResolvedModDownload {
        url: "https://example.com/sample.jar".into(),
        file_name: "sample.jar".into(),
        primary_hash: None,
        sha256: Some(sha256_file_sync(&downloaded).unwrap()),
        sha1: None,
        sha512: None,
        expected_size: None,
        allow_missing_hash: false,
    };
    let error = commit_downloaded_mod(&ctx, &data, &p, spec, &downloaded, before)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert!(!data.join("instances/test/mods/sample.jar").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn mod_install_rejects_directory_swap_after_locked_binding() {
    let temp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        temp.path().join("app"),
        temp.path().join("data"),
    ))
    .unwrap();
    core.create_instance(&crate::types::InstanceConfig::new(
        "swap",
        "Swap",
        "2025-01-01T00:00:00Z",
        GameSpec {
            mc_version: "1.21.1".into(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
        },
    ))
    .await
    .unwrap();
    let db = core.db().unwrap();
    let _guard = core
        .instance_locks()
        .acquire_for_write("swap", db)
        .await
        .unwrap();
    let (bound, _, fingerprint) = core.bind_instance("swap").unwrap();
    let moved = bound.path().with_file_name("moved");
    std::fs::rename(bound.path(), &moved).unwrap();
    std::fs::create_dir(bound.path()).unwrap();
    std::fs::copy(
        moved.join("instance.toml"),
        bound.path().join("instance.toml"),
    )
    .unwrap();
    let source = temp.path().join("test.jar");
    std::fs::write(&source, b"fake jar bytes").unwrap();
    let error = install_verified_mod_file_bound(
        &bound,
        "swap",
        Some(&fingerprint),
        "test.jar",
        &source,
        &sha256_file_sync(&source).unwrap(),
        None,
        &core.snapshot_manager(),
        &core.trash_store().unwrap(),
        db,
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert!(!moved.join("mods/test.jar").exists());
    assert!(!bound.path().join("mods/test.jar").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn mod_install_resolves_target_only_after_acquiring_write_lock() {
    use std::fs;
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let dispatcher = CommandDispatcher::new(
        AppCore::open(FsPaths::from_roots(temp.path().join("app"), &data)).unwrap(),
        DispatchChannel::DesktopUi,
    );
    let call = CallRequest {
        command: "instance.create".into(),
        params: json!({"id":"target","name":"Target","mc_version":"1.21.1"}),
        confirm_token: None,
    };
    let cancel = CancellationToken::new();
    dispatcher
        .dispatch(call.clone(), cancel.clone())
        .await
        .unwrap();
    let ctx = Invocation {
        dispatcher: &dispatcher,
        request: &call,
        cancel,
        confirmed: false,
        session_id: None,
        call_id: None,
    };
    let params = serde_json::from_value(json!({"instance_id":"target"})).unwrap();
    let target = load_target_env_async(&ctx, &data, "target", None)
        .await
        .unwrap();
    let source = temp.path().join("downloaded.jar");
    fs::write(&source, b"downloaded jar").unwrap();
    let spec = ResolvedModDownload {
        url: "https://example.com/test.jar".into(),
        file_name: "test.jar".into(),
        primary_hash: None,
        expected_size: None,
        sha256: Some(sha256_file_sync(&source).unwrap()),
        sha1: None,
        sha512: None,
        allow_missing_hash: false,
    };
    let root = dispatcher.core().instance_dir("target").unwrap();
    let moved = root.with_file_name("original");
    let unrelated = root.with_file_name("unrelated");
    fs::create_dir_all(unrelated.join(".dmc")).unwrap();
    fs::copy(root.join("instance.toml"), unrelated.join("instance.toml")).unwrap();
    let lock = dispatcher
        .core()
        .instance_locks()
        .acquire_for_write("target", dispatcher.core().db().unwrap())
        .await
        .unwrap();
    fs::rename(&root, &moved).unwrap();
    symlink(&unrelated, &root).unwrap();

    let commit = commit_downloaded_mod(&ctx, &data, &params, spec, &source, target);
    tokio::pin!(commit);
    assert!(futures_util::poll!(&mut commit).is_pending());
    fs::remove_file(&root).unwrap();
    fs::rename(&moved, &root).unwrap();
    drop(lock);

    assert_eq!(commit.await.unwrap().mutation_rev, 1);
    assert_eq!(
        fs::read(root.join("mods/test.jar")).unwrap(),
        b"downloaded jar"
    );
    assert!(!unrelated.join("mods/test.jar").exists());
}

#[test]
fn staged_multi_digest_matches_independent_hashes_across_buffer_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("staged.jar");
    let data: Vec<_> = (0..2 * crate::storage::HASH_BUFFER_BYTES + 17)
        .map(|i| i as u8)
        .collect();
    std::fs::write(&path, &data).unwrap();
    let sha1 = hex::encode(sha1::Sha1::digest(&data));
    let sha256 = hex::encode(sha2::Sha256::digest(&data));
    let sha512 = hex::encode(Sha512::digest(&data));
    for requested1 in [None, Some(sha1.as_str())] {
        for requested512 in [None, Some(sha512.as_str())] {
            assert_eq!(
                verify_downloaded_hashes(&path, Some(&sha256), requested1, requested512).unwrap(),
                sha256
            );
        }
    }
    for expected in [
        (Some("bad"), None, None),
        (None, Some("bad"), None),
        (None, None, Some("bad")),
    ] {
        assert_eq!(
            verify_downloaded_hashes(&path, expected.0, expected.1, expected.2)
                .unwrap_err()
                .code,
            ErrorCode::HashMismatch
        );
    }
    assert_eq!(
        verify_spec_hashes(&path, None, None, None, false)
            .unwrap_err()
            .code,
        ErrorCode::HashMismatch
    );
    assert_eq!(
        verify_spec_hashes(&path, None, None, None, true).unwrap(),
        sha256
    );
}

#[tokio::test]
async fn bbsmc_non_modpack_resolution_handles_direct_and_manual_links_across_all_kinds() {
    use crate::content::asset_install::{asset_rel, PlayerAssetKind};
    use crate::content::search::bbsmc::tag_bbsmc_version;

    let tmp = tempfile::tempdir().unwrap();
    let dispatcher = CommandDispatcher::new(
        AppCore::open(FsPaths::from_roots(
            tmp.path().join("app"),
            tmp.path().join("data"),
        ))
        .unwrap(),
        DispatchChannel::DesktopUi,
    );
    let call = CallRequest {
        command: "content.install".into(),
        params: json!({}),
        confirm_token: None,
    };
    let ctx = Invocation {
        dispatcher: &dispatcher,
        request: &call,
        cancel: CancellationToken::new(),
        confirmed: false,
        session_id: None,
        call_id: None,
    };

    // 1. Direct CDN .jar mod & .zip shader/resourcepack/datapack resolve to Download
    let mut direct_mod: ModrinthVersion = serde_json::from_value(json!({
        "id": "v_mod_1",
        "project_id": "bbs_demo",
        "version_number": "1.0.0",
        "game_versions": ["1.21.1"],
        "loaders": ["Fabric"],
        "files": [{
            "hashes": {},
            "url": "https://cdn.bbsmc.net/bbsmc/mods/DemoMod.JAR",
            "filename": "DemoMod.JAR",
            "primary": true,
            "size": 4096
        }]
    }))
    .unwrap();
    tag_bbsmc_version(&mut direct_mod, "bbs_demo", "mod");
    let game = GameSpec {
        mc_version: "1.21.1".into(),
        loader: LoaderKind::Fabric,
        loader_version: "0.16.10".into(),
    };
    let direct_mods = [direct_mod];
    let picked = mod_download::select_version(&direct_mods, Some("v_mod_1"), &game).unwrap();
    let mod_res = bbsmc_ops::resolve_bbsmc_version(&ctx, "bbs_demo", "mod", picked, |n| {
        n.to_ascii_lowercase().ends_with(".jar") && mod_rel(n).is_ok()
    })
    .await
    .unwrap();
    match mod_res {
        DownloadResolution::Download(spec) => {
            assert_eq!(spec.file_name, "DemoMod.JAR");
            assert!(spec.allow_missing_hash);
        }
        DownloadResolution::ManualDownload(_) => panic!("expected direct download for CDN .JAR"),
    }

    for (kind_label, asset_kind, file_name) in [
        ("shader", PlayerAssetKind::ShaderPack, "Complementary.zip"),
        (
            "resourcepack",
            PlayerAssetKind::ResourcePack,
            "Faithful.zip",
        ),
        ("datapack", PlayerAssetKind::DataPack, "Terralith.zip"),
    ] {
        let mut direct_asset: ModrinthVersion = serde_json::from_value(json!({
            "id": format!("v_{kind_label}"),
            "project_id": "bbs_pack",
            "version_number": "2.0",
            "game_versions": ["1.21.1"],
            "loaders": [],
            "files": [{
                "hashes": { "sha1": "0123456789abcdef0123456789abcdef01234567" },
                "url": format!("https://cdn.bbsmc.net/bbsmc/{kind_label}/{file_name}"),
                "filename": file_name,
                "primary": true,
                "size": 2048
            }]
        }))
        .unwrap();
        tag_bbsmc_version(&mut direct_asset, "bbs_pack", kind_label);
        let res =
            bbsmc_ops::resolve_bbsmc_version(&ctx, "bbs_pack", kind_label, &direct_asset, |n| {
                asset_rel(asset_kind, n).is_ok()
            })
            .await
            .unwrap();
        assert!(matches!(res, DownloadResolution::Download(spec) if spec.file_name == file_name));

        // 2. Manual/pan external link returns structured guidance instead of Modrinth 404
        let mut pan_asset: ModrinthVersion = serde_json::from_value(json!({
            "id": format!("v_pan_{kind_label}"),
            "project_id": "bbs_pan",
            "version_number": "2.1",
            "files": [{
                "hashes": {},
                "url": "https://pan.quark.cn/s/abc123456",
                "filename": "",
                "primary": false,
                "size": 0
            }]
        }))
        .unwrap();
        tag_bbsmc_version(&mut pan_asset, "bbs_pan", kind_label);
        let manual =
            bbsmc_ops::resolve_bbsmc_version(&ctx, "bbs_pan", kind_label, &pan_asset, |n| {
                asset_rel(asset_kind, n).is_ok()
            })
            .await
            .unwrap();
        match manual {
            DownloadResolution::ManualDownload(val) => {
                assert_eq!(val["installed"], false);
                assert_eq!(val["requires_manual_download"], true);
                assert_eq!(val["source"], "bbsmc");
                assert_eq!(val["content_kind"], kind_label);
                assert_eq!(val["external_url"], "https://pan.quark.cn/s/abc123456");
                assert_eq!(
                    val["external_download_url"],
                    "https://pan.quark.cn/s/abc123456"
                );
            }
            DownloadResolution::Download(_) => panic!("expected ManualDownload for pan link"),
        }
    }

    // 3. Invalid bbsmc: ID is caught by BBSMC branch (not Modrinth 404) for both mod & shader
    dispatcher
        .dispatch(
            CallRequest {
                command: "instance.create".into(),
                params: json!({"id": "bbs_inst", "name": "BBSMC Test", "mc_version": "1.21.1"}),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    for kind in ["mod", "shader", "resourcepack", "datapack"] {
        let err = dispatcher
            .dispatch(
                CallRequest {
                    command: "content.install".into(),
                    params: json!({
                        "instance_id": "bbs_inst",
                        "content_kind": kind,
                        "source": "bbsmc",
                        "project_id_or_slug": "bbsmc:../bad"
                    }),
                    confirm_token: None,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams);
        assert!(err.message.contains("BBSMC"), "kind={kind} err={err:?}");
    }
}

#[test]
fn modrinth_slug_uppercase_jar_sha512_only_and_cdn_validation_work_in_core() {
    use crate::content::search::modrinth::primary_file;

    let sha512 = "a".repeat(128);
    let version: ModrinthVersion = serde_json::from_value(json!({
        "id": "ver_sha512",
        "project_id": "AANobbMI",
        "version_number": "0.6.0",
        "game_versions": ["1.21.1"],
        "loaders": ["fabric"],
        "files": [{
            "filename": "Sodium-Fabric-0.6.0.JAR",
            "url": "https://cdn.modrinth.com/data/AANobbMI/versions/ver_sha512/Sodium-Fabric-0.6.0.JAR",
            "primary": true,
            "size": 1024,
            "hashes": { "sha512": sha512 }
        }]
    }))
    .unwrap();
    let game = GameSpec {
        mc_version: "1.21.1".into(),
        loader: LoaderKind::Fabric,
        loader_version: "0.16.10".into(),
    };
    let versions = [version];
    let selected = mod_download::select_version(&versions, Some("ver_sha512"), &game).unwrap();
    let file = primary_file(selected).expect("uppercase .JAR + sha512-only must be accepted");
    let spec = mod_download::build_resolved_from_file(file).unwrap();
    assert_eq!(spec.file_name, "Sodium-Fabric-0.6.0.JAR");
    assert!(spec.sha512.is_some());
    assert!(!spec.allow_missing_hash);

    // Untrusted non-cdn.modrinth.com URL must be rejected
    let evil: ModrinthVersion = serde_json::from_value(json!({
        "id": "ver_evil",
        "project_id": "AANobbMI",
        "version_number": "0.6.0",
        "game_versions": ["1.21.1"],
        "loaders": ["fabric"],
        "files": [{
            "filename": "evil.jar",
            "url": "https://evil.example.com/evil.jar",
            "primary": true,
            "size": 1024,
            "hashes": { "sha512": sha512 }
        }]
    }))
    .unwrap();
    assert!(primary_file(&evil).is_none());
}

#[tokio::test]
async fn formal_content_and_workspace_commands_accept_id_alias_consistently() {
    let tmp = tempfile::tempdir().unwrap();
    let dispatcher = CommandDispatcher::new(
        AppCore::open(FsPaths::from_roots(
            tmp.path().join("app"),
            tmp.path().join("data"),
        ))
        .unwrap(),
        DispatchChannel::DesktopUi,
    );
    dispatcher
        .dispatch(
            CallRequest {
                command: "instance.create".into(),
                params: json!({"id": "alias_inst", "name": "Alias", "mc_version": "1.21.1"}),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let root = dispatcher.core().instance_dir("alias_inst").unwrap();
    std::fs::create_dir_all(root.join("mods")).unwrap();
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(root.join("mods/demo.jar"), b"jar").unwrap();

    for (cmd, params) in [
        ("jar.inspect", json!({"id": "alias_inst", "compact": true})),
        ("crash.analyze", json!({"id": "alias_inst"})),
        (
            "workspace.write",
            json!({"id": "alias_inst", "rel_path": "options.txt", "text": "fov:70\n"}),
        ),
        (
            "workspace.list",
            json!({"id": "alias_inst", "rel_path": "config"}),
        ),
        (
            "workspace.read",
            json!({"id": "alias_inst", "rel_path": "options.txt"}),
        ),
        (
            "workspace.edit",
            json!({"id": "alias_inst", "rel_path": "options.txt", "old": "fov:70", "new": "fov:90"}),
        ),
        (
            "workspace.search",
            json!({"id": "alias_inst", "rel_path": "options.txt", "query": "fov"}),
        ),
        (
            "mod.toggle",
            json!({"id": "alias_inst", "file_name": "demo.jar", "enable": false}),
        ),
        (
            "mod.remove",
            json!({"id": "alias_inst", "file_name": "demo.jar.disabled"}),
        ),
        (
            "workspace.delete",
            json!({"id": "alias_inst", "rel_path": "options.txt"}),
        ),
    ] {
        dispatcher
            .dispatch(
                CallRequest {
                    command: cmd.into(),
                    params,
                    confirm_token: None,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap_or_else(|e| panic!("{cmd} failed with id alias: {e:?}"));
    }
}
