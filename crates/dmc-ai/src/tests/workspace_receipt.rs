//! 验证同修订号的快照有歧义或原文不匹配时，不能启用撤回。

use super::*;
use dmc_core::storage::FsPaths;
use dmc_core::{GameSpec, InstanceConfig, LoaderKind};
use std::fs;

#[tokio::test]
async fn workspace_receipt_rejects_ambiguous_or_stale_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        temp.path().join("app"),
        temp.path().join("data"),
    ))
    .unwrap();
    let instance = "receipt";
    core.create_instance(&InstanceConfig::new(
        instance,
        "测试版本",
        "2026-11-25T00:00:00Z",
        GameSpec {
            mc_version: "1.21.1".into(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
        },
    ))
    .await
    .unwrap();
    let root = core.instance_dir(instance).unwrap();
    let path = "options.txt";
    fs::write(root.join(path), "unrelated").unwrap();
    let stale = core
        .snapshot_manager()
        .create_snapshot(&root, 0, "workspace_edit", &BTreeMap::new())
        .unwrap();
    fs::write(root.join(path), "original").unwrap();
    let edited = core
        .workspace_edit(instance, path, "original", "edited")
        .await
        .unwrap();
    let verify = || workspace_receipt(&core, instance, 0, path, &edited);
    assert!(verify().await.unwrap().interrupted);
    let snapshots = root.join(".dmc/snapshots");
    let correct = core
        .list_instance_snapshots(instance)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.snapshot_id != stale.snapshot_id && s.op_kind == "workspace_edit")
        .unwrap();
    let hold = temp.path().join("hold");
    fs::rename(snapshots.join(&correct.snapshot_id), &hold).unwrap();
    assert!(verify().await.unwrap().interrupted);
    fs::rename(&hold, snapshots.join(&correct.snapshot_id)).unwrap();
    fs::remove_dir_all(snapshots.join(stale.snapshot_id)).unwrap();
    assert!(!verify().await.unwrap().interrupted);
}
