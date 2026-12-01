//! Exercise the exact handle-relative reads used by model replay and desktop previews.

use super::*;
use std::fs;

const ID: &str = "img_01ARZ3NDEKTSV4RRFFQ69G5FAV";
const GIF: &[u8] = b"GIF89a-test";

fn fixture() -> (tempfile::TempDir, FsPaths, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(tmp.path().join("app"), tmp.path());
    let dir = SessionDir::open(&paths.data_root, "alice", true).unwrap();
    dir.write_new(&format!("{ID}.gif"), GIF).unwrap();
    let path = paths.data_root.join("cache/artifacts/alice");
    (tmp, paths, path)
}

fn assert_blocked(paths: &FsPaths) {
    assert!(read_session_image_data_url(paths, "alice", ID, "image/gif").is_err());
    assert!(read_session_image_any(paths, "alice", ID).is_err());
}

#[test]
fn replay_validates_owner_and_mime_on_each_read() {
    let (_tmp, paths, dir) = fixture();
    assert!(read_session_image_data_url(&paths, "alice", ID, "image/gif").is_ok());
    fs::write(dir.join(SESSION_OWNER), "bob").unwrap();
    assert_blocked(&paths);
    fs::write(dir.join(SESSION_OWNER), "alice").unwrap();
    let image = dir.join(format!("{ID}.gif"));
    for content in [&b"unrelated private contents"[..], b"\xff\xd8\xffjpeg"] {
        fs::write(&image, content).unwrap();
        assert_blocked(&paths);
    }
    let file = fs::File::create(&image).unwrap();
    file.set_len(MAX_IMAGE_BYTES as u64 + 1).unwrap();
    drop(file);
    assert_blocked(&paths);
}

#[cfg(unix)]
#[test]
fn linked_owner_image_and_session_are_rejected_even_with_valid_contents() {
    use std::os::unix::fs::symlink;
    let (tmp, paths, dir) = fixture();
    let outside = tmp.path().join("outside.gif");
    fs::write(&outside, GIF).unwrap();
    let image = dir.join(format!("{ID}.gif"));
    fs::remove_file(&image).unwrap();
    symlink(&outside, &image).unwrap();
    assert_blocked(&paths);
    fs::remove_file(&image).unwrap();
    fs::write(&image, GIF).unwrap();
    let marker = dir.join(SESSION_OWNER);
    fs::write(&outside, b"alice").unwrap();
    fs::remove_file(&marker).unwrap();
    symlink(&outside, &marker).unwrap();
    assert_blocked(&paths);
    fs::remove_file(&marker).unwrap();
    fs::write(&marker, b"alice").unwrap();
    let moved = tmp.path().join("moved");
    fs::rename(&dir, &moved).unwrap();
    symlink(&moved, dir).unwrap();
    assert_blocked(&paths);
}

#[cfg(unix)]
#[test]
fn session_replacement_after_owner_check_cannot_redirect_the_open_handle() {
    let (tmp, paths, dir) = fixture();
    let bound = SessionDir::open(&paths.data_root, "alice", false).unwrap();
    fs::rename(&dir, tmp.path().join("original")).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join(SESSION_OWNER), "bob").unwrap();
    let name = format!("{ID}.gif");
    fs::write(dir.join(&name), b"GIF89a-other-session").unwrap();
    assert_eq!(read_image(&bound, &name, "image/gif").unwrap(), GIF);
    assert_blocked(&paths);
}
