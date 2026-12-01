//! Verify screenshot enumeration remains inside the originally opened directory.

#[cfg(unix)]
#[test]
fn listing_uses_bound_directory_after_name_replacement() {
    use super::*;
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("screenshots");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("held.png"), b"old").unwrap();
    let dir = open_bound_dir_under_root(tmp.path(), &["screenshots"]).unwrap();
    fs::rename(&path, tmp.path().join("moved")).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("replacement.png"), b"replacement").unwrap();
    for _ in 0..2 {
        let images = list_bound_screenshots(&dir).unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].file_name, "held.png");
        assert_eq!(images[0].size_bytes, 3);
    }
}
