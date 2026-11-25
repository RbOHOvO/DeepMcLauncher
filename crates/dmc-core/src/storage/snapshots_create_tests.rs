//! 快照拒绝向已被替换的实例根写入元数据。

use std::fs;

use super::*;
use crate::ErrorCode;

#[test]
fn pre_snapshot_rejects_replaced_bound_instance_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("instance");
    let original = temp.path().join("original");
    fs::create_dir(&root).unwrap();
    fs::write(root.join(INSTANCE), b"id = 'instance'").unwrap();
    let bound = BoundDir::open(&root).unwrap();

    fs::rename(&root, &original).unwrap();
    fs::create_dir(&root).unwrap();
    fs::copy(original.join(INSTANCE), root.join(INSTANCE)).unwrap();

    let error = SnapshotManager::new()
        .create_snapshot_bound(&bound, 0, "test", &BTreeMap::new())
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert!(!root.join(".dmc").exists());
    assert!(!original.join(".dmc").exists());
}

#[test]
fn bound_snapshot_scan_and_hashing_read_only_the_bound_inode_even_if_path_is_swapped() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("instance");
    let moved = temp.path().join("moved-original");
    fs::create_dir_all(root.join("mods")).unwrap();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(root.join(INSTANCE), b"id = 'instance'").unwrap();
    fs::write(root.join("mods/real.jar"), b"real-mod-bytes").unwrap();
    fs::write(root.join("config/real.toml"), b"k = 1").unwrap();
    let bound = BoundDir::open(&root).unwrap();

    // 将原目录移走并在原路径放置同名替换目录，验证扫描与哈希均走原始绑定句柄而非路径重开。
    fs::rename(&root, &moved).unwrap();
    fs::create_dir_all(root.join("mods")).unwrap();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(root.join(INSTANCE), b"id = 'decoy'").unwrap();
    fs::write(root.join("mods/decoy.jar"), b"decoy-mod-bytes").unwrap();
    fs::write(root.join("config/decoy.toml"), b"k = 999").unwrap();

    let mods =
        scan_blob_entries_bound(&bound, &["mods"], mod_path, &BTreeMap::new(), None).unwrap();
    assert_eq!(mods.len(), 1);
    assert_eq!(mods[0].rel_path, "mods/real.jar");
    assert_eq!(mods[0].size_bytes, b"real-mod-bytes".len() as u64);

    let configs = config_paths_bound(&bound).unwrap();
    assert_eq!(configs, vec!["config/real.toml", "instance.toml"]);
}
