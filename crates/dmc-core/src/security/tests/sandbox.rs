//! Instance-relative access and symlink resolution tests.

use super::*;
use crate::error::ErrorCode;
use SandboxAccessMode::{CoreInternal, PlayerContent};

#[test]
fn validates_new_descendants_without_creating_them() {
    let root = tempfile::tempdir().unwrap();
    let result = resolve_in_sandbox(root.path(), r"config\new/deep/a.toml", PlayerContent).unwrap();
    assert_eq!(
        result,
        root.path()
            .canonicalize()
            .unwrap()
            .join("config/new/deep/a.toml")
    );
    assert!(!result.exists());
}

#[test]
fn rejects_cross_platform_and_ambiguous_paths_even_for_internal_callers() {
    let root = tempfile::tempdir().unwrap();
    for relative in [
        "",
        ".",
        "./",
        "/",
        "../config",
        "mods/a/../b",
        r"mods\..\b",
        "/host",
        r"C:\host",
        r"C:host",
        r"\\host\share",
        r"\\?\UNC\server\share",
        r"\\?\C:\host",
        r"\\.\pipe\x",
        "mods/file:stream",
        "config/x\0y",
        "mods/nUl.jar",
        "config/COM1",
        "config/lpt³.old",
        "Saves./a",
        "MODS /a",
    ] {
        assert_eq!(
            resolve_in_sandbox(root.path(), relative, CoreInternal)
                .unwrap_err()
                .code,
            ErrorCode::SandboxViolation,
            "{relative:?}"
        );
    }
}

#[test]
fn player_content_only_opens_player_files() {
    let root = tempfile::tempdir().unwrap();
    for relative in [
        "SAVES/world",
        "Instance.Toml",
        ".DMC",
        ".dmc/snapshots/new",
        ".DMC/pending_op.json",
        ".DMC/Sessions/id",
        ".dmc/future_ledger",
        "options.txt/child",
        "other",
        ".dmc/PROJECT.md/child",
    ] {
        assert_eq!(
            resolve_in_sandbox(root.path(), relative, PlayerContent)
                .unwrap_err()
                .code,
            ErrorCode::SandboxViolation,
            "{relative}"
        );
        assert!(resolve_in_sandbox(root.path(), relative, CoreInternal).is_ok());
    }
    for relative in [".dmc/PROJECT.md", "mods/a.jar", "options.txt", "config/x"] {
        assert!(resolve_in_sandbox(root.path(), relative, PlayerContent).is_ok());
    }
}

#[cfg(unix)]
#[test]
fn rejects_existing_and_dangling_link_escapes_and_protected_aliases() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    for dir in ["config", ".dmc/sessions", "SaVes"] {
        fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    for (name, destination) in [
        ("outside", outside.path().to_owned()),
        ("dangling", outside.path().join("missing")),
        ("worlds", root.path().join("SaVes")),
        ("private", root.path().join(".dmc/sessions")),
    ] {
        symlink(destination, root.path().join("config").join(name)).unwrap();
        let relative = format!("config/{name}/future/file");
        assert_eq!(
            resolve_in_sandbox(root.path(), relative, PlayerContent)
                .unwrap_err()
                .code,
            ErrorCode::SandboxViolation
        );
    }
    symlink(root.path().join("config"), root.path().join("config/alias")).unwrap();
    assert!(resolve_in_sandbox(root.path(), "config/alias/file", PlayerContent).is_ok());
}
