//! Save restore recovery across interrupted publication and untrusted directory entries.

use super::*;

#[test]
fn list_saves_recovers_displaced_world_with_or_without_staging() {
    for staged_present in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let id = Ulid::new();
        let staged = format!(".restore-staging-{id}");
        let displaced = format!(".restore-previous-{id}");
        world(root, &displaced, b"original");
        if staged_present {
            world(root, &staged, b"restored");
        }
        let journal = root.join(".dmc/pending_save_restore.json");
        fs::create_dir(journal.parent().unwrap()).unwrap();
        fs::write(
            &journal,
            serde_json::to_vec(&serde_json::json!({
                "world_name": "World",
                "displaced_name": displaced,
                "staged_name": staged,
                "phase": "Displacing",
            }))
            .unwrap(),
        )
        .unwrap();

        let saves = list_saves(root).unwrap();
        assert_eq!(
            saves
                .iter()
                .map(|world| world.name.as_str())
                .collect::<Vec<_>>(),
            ["World"]
        );
        let expected: &[u8] = if staged_present {
            b"restored"
        } else {
            b"original"
        };
        assert_eq!(
            fs::read(root.join("saves/World/level.dat")).unwrap(),
            expected
        );
        assert_no_staging(root);
        assert!(!journal.exists());
    }
}

#[test]
fn staging_restore_recovery_cleans_partial_tree_and_preserves_world() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let original = world(root, "Original", b"original");
    let journal = recovery::SaveRestoreJournal::new("Original", Ulid::new());
    journal.begin(root).unwrap();
    let staging = root
        .join("saves")
        .join(journal.staged_name)
        .join("region/nested");
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("unfinished.mca"), b"partial").unwrap();
    let saves = list_saves(root).unwrap();
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].name, "Original");
    assert_eq!(fs::read(original.join("level.dat")).unwrap(), b"original");
    assert_no_staging(root);
    assert!(!root.join(".dmc/pending_save_restore.json").exists());
}

#[cfg(unix)]
#[test]
fn staging_restore_recovery_rejects_link_children() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let original = world(root, "Original", b"original");
    let journal = recovery::SaveRestoreJournal::new("Original", Ulid::new());
    journal.begin(root).unwrap();
    let stage = root.join("saves").join(journal.staged_name);
    fs::create_dir(&stage).unwrap();
    symlink(&original, stage.join("link")).unwrap();
    assert!(list_saves(root).is_err());
    assert_eq!(fs::read(original.join("level.dat")).unwrap(), b"original");
}

#[cfg(unix)]
#[test]
fn save_recovery_and_publish_reject_linked_saves_and_instance_root() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("instance");
    let outside = temp.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    let restore = recovery::SaveRestoreJournal::new("World", Ulid::new());
    let journal = restore.begin(&root).unwrap();
    let staged = outside.join(&restore.staged_name);
    fs::create_dir(&staged).unwrap();
    let marker = staged.join("level.dat");
    fs::write(&marker, b"outside").unwrap();
    let saves = root.join("saves");
    symlink(&outside, &saves).unwrap();
    let alias = temp.path().join("alias");
    symlink(&root, &alias).unwrap();

    for via in [&root, &alias] {
        assert_eq!(
            recover_pending_save_restore(via).unwrap_err().code,
            ErrorCode::SandboxViolation
        );
    }
    let mut extracting = true;
    assert_eq!(
        restore
            .publish(&saves, &journal, false, &mut extracting)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    assert!(extracting);
    assert!(root.join(".dmc/pending_save_restore.json").is_file());
    assert_eq!(fs::read(marker).unwrap(), b"outside");
    assert!(!outside.join("World").exists());
}

#[cfg(unix)]
#[test]
fn restore_refuses_link_before_displacing_live_save() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let original = world(root, "World", b"original");
    let archive = root.join("replacement.zip");
    zip_fixture(&archive, &[("level.dat", b"replacement")]);
    std::os::unix::fs::symlink(&archive, original.join("link")).unwrap();
    assert_eq!(
        restore_save(root, &archive, "World").unwrap_err().code,
        ErrorCode::SandboxViolation
    );
    assert_eq!(fs::read(original.join("level.dat")).unwrap(), b"original");
    assert_no_staging(root);
    assert!(!root.join(".dmc/pending_save_restore.json").exists());
}

#[cfg(unix)]
#[test]
fn restore_keeps_world_when_an_existing_directory_cannot_be_cleaned() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let original = world(root, "World", b"original");
    let protected = original.join("region");
    fs::create_dir(&protected).unwrap();
    fs::set_permissions(&protected, fs::Permissions::from_mode(0o555)).unwrap();
    let archive = root.join("replacement.zip");
    zip_fixture(&archive, &[("level.dat", b"replacement")]);
    assert!(restore_save(root, &archive, "World").is_err());
    fs::set_permissions(&protected, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(fs::read(original.join("level.dat")).unwrap(), b"original");
    assert_no_staging(root);
}
