//! 补丁缓存的离线回读、损坏降级、键约束与路径边界测试。

use super::*;
use crate::types::LoaderLibrary;
use serde_json::{json, Value};

fn patch(pool: &SharedPool) -> LoaderProfilePatch {
    LoaderProfilePatch {
        loader: LoaderKind::Fabric,
        loader_version: "0.16.10".into(),
        main_class: "example.Main".into(),
        extra_jvm_args: vec![],
        extra_game_args: vec![],
        libraries: vec![LoaderLibrary {
            name: "example:lib:1".into(),
            path: pool.library_path("example/lib/1/lib-1.jar").unwrap(),
            sha1: None,
            url: None,
            size: None,
        }],
        recommended_companion_mods: vec!["fabric-api".into()],
    }
}

#[tokio::test]
async fn patch_cache_round_trip_replacement_and_pool_move() {
    let dir = tempfile::tempdir().unwrap();
    let pool = SharedPool::from_data_root(&dir.path().join("old"));
    let mut patch = patch(&pool);
    write(&pool, "1.21.1", &patch).await.unwrap();
    patch.main_class = "example.NewMain".into();
    write(&pool, "1.21.1", &patch).await.unwrap();
    let migrated = SharedPool::from_data_root(&dir.path().join("new"));
    std::fs::rename(dir.path().join("old"), dir.path().join("new")).unwrap();
    patch.libraries[0].path = migrated.library_path("example/lib/1/lib-1.jar").unwrap();
    assert_eq!(
        read(&migrated, "1.21.1", patch.loader, &patch.loader_version)
            .await
            .unwrap(),
        Some(patch)
    );
}

#[tokio::test]
async fn patch_cache_rejects_invalid_segments_keys_and_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let pool = SharedPool::from_data_root(dir.path());
    let patch = patch(&pool);
    let loader = patch.loader;
    let version = &patch.loader_version;
    assert!(read(&pool, "1.21.1", loader, version)
        .await
        .unwrap()
        .is_none());
    assert!(write(&pool, "../escape", &patch).await.is_err());
    assert!(read(&pool, "1.21.1", loader, "../escape").await.is_err());
    write(&pool, "1.21.1", &patch).await.unwrap();
    let path = pool
        .pool_root()
        .join("loaders/fabric/1.21.1/0.16.10.patch.json");
    let original: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for (ptr, value) in [
        ("/schema_version", json!(2)),
        ("/mc_version", json!("1.20.1")),
        ("/loader", json!("quilt")),
        ("/loader_version", json!("0.1")),
        ("/patch/loader", json!("forge")),
        ("/patch/loader_version", json!("0.1")),
        ("/patch/main_class", json!(" ")),
        ("/patch/libraries/0/path", json!("../escape")),
    ] {
        let mut bad = original.clone();
        *bad.pointer_mut(ptr).unwrap() = value;
        std::fs::write(&path, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(
            read(&pool, "1.21.1", loader, version)
                .await
                .unwrap()
                .is_none(),
            "{ptr}"
        );
    }
    std::fs::write(path, b"{").unwrap();
    assert!(read(&pool, "1.21.1", loader, version)
        .await
        .unwrap()
        .is_none());
}
