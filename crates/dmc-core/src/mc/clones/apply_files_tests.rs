//! 暂存刷盘后的保留配置预算与正式目标指纹回归测试。

use std::fs;

use super::*;
use crate::storage::{compute_toml_fingerprint, PendingOpItem};
use crate::ErrorCode;

#[test]
fn staged_apply_rechecks_retained_config_growth_and_formal_target_drift() {
    let tmp = tempfile::tempdir().unwrap();
    let formal = tmp.path().join("formal");
    let clone = tmp.path().join("clone");
    for dir in [
        formal.join("config"),
        formal.join(".dmc"),
        clone.join("config"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    let rel = "config/selected.txt";
    fs::write(formal.join(rel), "old").unwrap();
    fs::write(clone.join(rel), "new").unwrap();
    fs::write(formal.join(INSTANCE), "name = 'test'").unwrap();
    for index in 0..4 {
        fs::File::create(formal.join(format!("config/retained-{index}")))
            .unwrap()
            .set_len(4 * 1024 * 1024 - 200_000)
            .unwrap();
    }
    let old = Some(compute_toml_fingerprint(b"old"));
    let new = Some(compute_toml_fingerprint(b"new"));
    use crate::mc::clones::CloneDiffKind;
    let entry = CloneDiffEntry {
        rel_path: rel.into(),
        kind: CloneDiffKind::Modified,
        base_sha256: old.clone(),
        current_formal_sha256: old.clone(),
        clone_sha256: new.clone(),
        conflicts_with_formal: false,
    };
    let journal = PendingOpJournal {
        pre_snapshot_id: "snapshot".into(),
        op_kind: "apply_clone".into(),
        created_at: 0,
        items: vec![PendingOpItem {
            rel_path: rel.into(),
            existed_before: true,
            old_sha256: old.clone(),
            expected_new_sha256: new,
            old_backup_ref: None,
        }],
    };
    let config_bytes = b"name = 'test'";
    let config_size = config_bytes.len() as u64;
    check_post_merge_budget(&formal, &[&entry], config_size, |_| Ok(3)).unwrap();
    let bound = BoundDir::open(&formal.canonicalize().unwrap()).unwrap();
    let mut staged = prepare_files(&bound, &clone, &journal, config_bytes).unwrap();
    for index in 0..4 {
        fs::OpenOptions::new()
            .write(true)
            .open(formal.join(format!("config/retained-{index}")))
            .unwrap()
            .set_len(4 * 1024 * 1024)
            .unwrap();
    }
    let error = check_post_merge_budget(&formal, &[&entry], config_size, |rel| staged[rel].size())
        .unwrap_err();
    assert!(error.message.contains("16 MiB"));
    fs::write(formal.join(rel), "edited after staging").unwrap();
    let error = staged.get_mut(rel).unwrap().commit(&old).unwrap_err();
    assert_eq!(error.code, ErrorCode::InstanceBusy);
    assert_eq!(
        fs::read_to_string(formal.join(rel)).unwrap(),
        "edited after staging"
    );
}
