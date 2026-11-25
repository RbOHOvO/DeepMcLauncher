//! 副本启动元数据校验及预登记清理回归测试。

use std::{collections::BTreeMap, fs};

use super::*;
use crate::storage::FsPaths;
use crate::types::{GameSpec, InstanceConfig, LoaderKind};

async fn managed_clone() -> (tempfile::TempDir, AppCore, String, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let core = AppCore::open(FsPaths::from_roots(temp.path().join("app"), &data)).unwrap();
    core.create_instance(&InstanceConfig::new(
        "source",
        "Source",
        "2025-01-01T00:00:00Z",
        GameSpec {
            mc_version: "1.21.1".into(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
        },
    ))
    .await
    .unwrap();
    let id = core.create_instance_clone("source").await.unwrap().clone_id;
    (temp, core, id, data)
}

#[tokio::test]
async fn corrupt_managed_clone_metadata_blocks_launch() {
    let (_tmp, core, id, data) = managed_clone().await;
    let meta = data.join("clones").join(&id).join("clone_meta.json");
    fs::write(meta, b"{corrupt").unwrap();
    let spec = LaunchCommandSpec {
        program: data.join("must-not-spawn"),
        working_dir: PathBuf::new(),
        args: Vec::new(),
        env: BTreeMap::new(),
    };
    let error = core
        .launch_custom_command_for_instance("source", Some(&id), &spec, Vec::new(), false)
        .await
        .unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::InvalidParams);
    assert!(core
        .db()
        .unwrap()
        .list_active_for_clone(&id)
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn dropped_pending_trial_guard_clears_persisted_registration() {
    let (_tmp, _core, id, data) = managed_clone().await;
    let meta = data.join("clones").join(&id).join("clone_meta.json");
    let read = || serde_json::from_slice::<serde_json::Value>(&fs::read(&meta).unwrap()).unwrap();
    let guard = PendingTrialGuard::register(data, "source", id, "run_cancelled".into()).unwrap();
    assert_eq!(read()["pending_trial_run_id"], "run_cancelled");
    drop(guard);
    assert!(read()["pending_trial_run_id"].is_null());
}

#[tokio::test]
async fn cancelled_launch_cleans_pre_registration_without_spawning() {
    let (_tmp, core, id, data) = managed_clone().await;
    let working_dir = data.join("clones").join(&id);
    let p = core.persistent().unwrap();
    let guard = core
        .instance_locks
        .acquire_for_clone(&id, &p.db)
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let spec = LaunchCommandSpec {
        program: working_dir.join("must-not-spawn"),
        working_dir,
        args: Vec::new(),
        env: BTreeMap::new(),
    };
    let error = core
        .spawn_tracked_process(p, "source", Some(&id), spec, Vec::new(), guard, cancel)
        .await
        .unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::Cancelled);
    assert!(p.db.latest_clone_run_id(&id).unwrap().is_none());
    let metadata: serde_json::Value = serde_json::from_slice(
        &fs::read(data.join("clones").join(&id).join("clone_meta.json")).unwrap(),
    )
    .unwrap();
    assert!(metadata["pending_trial_run_id"].is_null());
    assert!(metadata["launch_fingerprints"].is_null());
}

#[tokio::test]
async fn mismatched_clone_source_is_rejected_before_registration_or_spawn() {
    let (_tmp, core, id, data) = managed_clone().await;
    let meta_path = data.join("clones").join(&id).join("clone_meta.json");
    let mut meta: serde_json::Value =
        serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    meta["source_instance_id"] = serde_json::json!("other");
    let tampered = serde_json::to_vec(&meta).unwrap();
    fs::write(&meta_path, &tampered).unwrap();

    let spec = LaunchCommandSpec {
        program: data.join("must-not-spawn"),
        working_dir: PathBuf::new(),
        args: Vec::new(),
        env: BTreeMap::new(),
    };
    let error = core
        .launch_custom_command_for_instance("source", Some(&id), &spec, Vec::new(), false)
        .await
        .unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::SandboxViolation);
    let error =
        clones::record_pending_trial(&data, "source", &id, "trial", BTreeMap::new()).unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::SandboxViolation);
    assert_eq!(fs::read(&meta_path).unwrap(), tampered);
    assert!(core
        .db()
        .unwrap()
        .latest_clone_run_id(&id)
        .unwrap()
        .is_none());
}
