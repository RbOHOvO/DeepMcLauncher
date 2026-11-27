//! 模组发布版本兼容性与下载后正式实例写锁内指纹检查。

use super::*;
use crate::commands::{CommandDispatcher, DispatchChannel};
use crate::content::search::modrinth::ModrinthVersion;
use crate::storage::{sha256_file_sync, FsPaths};
use crate::{AppCore, CallRequest, ErrorCode, LoaderKind};
use serde_json::json;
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
    };
    let p: InstallModParams = serde_json::from_value(json!({"instance_id": "test"})).unwrap();
    let before = load_target_env(&ctx, &data, &p.instance_id, None).unwrap();
    let mut changed = dispatcher.core().load_instance(&p.instance_id).unwrap();
    changed.game.mc_version = "1.21.4".into();
    dispatcher.core().save_instance(&mut changed).await.unwrap();

    let downloaded = tmp.path().join("downloaded.jar");
    std::fs::write(&downloaded, b"test jar").unwrap();
    let spec = ResolvedModDownload {
        url: "https://example.com/sample.jar".into(),
        file_name: "sample.jar".into(),
        primary_hash: None,
        sha256: None,
        sha1: None,
        sha512: None,
        expected_size: None,
    };
    let error = commit_downloaded_mod(&ctx, &data, &p, &spec, &downloaded, before)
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
    };
    let params = serde_json::from_value(json!({"instance_id":"target"})).unwrap();
    let target = load_target_env(&ctx, &data, "target", None).unwrap();
    let source = temp.path().join("downloaded.jar");
    fs::write(&source, b"downloaded jar").unwrap();
    let spec = ResolvedModDownload {
        url: "https://example.com/test.jar".into(),
        file_name: "test.jar".into(),
        primary_hash: None,
        expected_size: None,
        sha256: None,
        sha1: None,
        sha512: None,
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

    let commit = commit_downloaded_mod(&ctx, &data, &params, &spec, &source, target);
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
}
