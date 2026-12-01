//! Confirm the native directory opener refuses a stale directory at handoff.

#[cfg(unix)]
#[test]
fn replaced_directory_fails_at_opener_handoff() {
    use super::*;
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("selected");
    fs::create_dir(&path).unwrap();
    let bound = open_bound_dir_under_root(tmp.path(), &["selected"]).unwrap();
    assert!(directory_command(&bound).is_ok());
    fs::rename(&path, tmp.path().join("original")).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(directory_command(&bound).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn opener_resolves_dot_from_held_directory_if_name_changes_after_handoff_check() {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    let selected = tmp.path().join("selected");
    fs::create_dir(&selected).unwrap();
    fs::write(selected.join("identity"), b"original").unwrap();
    let bound = open_bound_dir_under_root(tmp.path(), &["selected"]).unwrap();
    let mut cmd = directory_command(&bound).unwrap();
    let name = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mock = tmp.path().join(name);
    fs::write(&mock, b"#!/bin/sh\n/bin/cat \"$1/identity\"\n").unwrap();
    fs::set_permissions(&mock, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(&selected, tmp.path().join("moved")).unwrap();
    fs::create_dir(&selected).unwrap();
    fs::write(selected.join("identity"), b"replacement").unwrap();
    let out = cmd.env("PATH", tmp.path()).output().await.unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    assert_eq!(out.stdout, b"original");
}
