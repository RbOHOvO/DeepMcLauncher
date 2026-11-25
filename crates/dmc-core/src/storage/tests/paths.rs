//! Directory layout, permissions and symlink checks.

use super::*;

#[test]
fn layout_is_private_and_idempotent() {
    let temp = tempfile::tempdir().unwrap();
    let p = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    for _ in 0..2 {
        p.ensure_app_dirs().unwrap();
        p.ensure_data_dirs().unwrap();
        p.check_same_volume().unwrap();
    }
    for dir in [
        p.app_dir.join("run"),
        p.data_root.join("pool/tools"),
        p.data_root.join("trash/blobs"),
    ] {
        assert!(dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        }
    }
}

#[cfg(unix)]
#[test]
fn refuses_redirected_subtree_before_creating_children() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let outside = temp.path().join("outside");
    fs::create_dir(&data).unwrap();
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, data.join("pool")).unwrap();
    let p = FsPaths::from_roots(temp.path().join("app"), data);
    assert!(p.ensure_data_dirs().is_err());
    assert!(!outside.join("assets").exists());
}
