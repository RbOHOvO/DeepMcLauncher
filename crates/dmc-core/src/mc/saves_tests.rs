//! 真实文件系统上的存档扫描、备份、还原回滚与安全边界测试。

use std::io::Write;
use zip::{write::SimpleFileOptions, ZipWriter};

use super::archive::{MAX_ZIP_BYTES, MAX_ZIP_ENTRIES};

use super::*;
use crate::error::ErrorCode;

fn world(root: &Path, name: &str, data: &[u8]) -> PathBuf {
    let world = root.join("saves").join(name);
    fs::create_dir_all(&world).unwrap();
    fs::write(world.join("level.dat"), data).unwrap();
    world
}

fn zip_fixture(path: &Path, entries: &[(&str, &[u8])]) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    for (name, data) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}

fn assert_no_staging(root: &Path) {
    for entry in fs::read_dir(root.join("saves")).unwrap() {
        assert!(!entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".restore-"));
    }
}

#[test]
fn resolves_shortcuts_and_lists_real_worlds_with_recursive_size() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    assert!(list_saves(root).unwrap().is_empty());
    assert_eq!(
        resolve_instance_subdir(root, InstanceSubdirKind::Root).unwrap(),
        root.canonicalize().unwrap()
    );
    assert_eq!(
        resolve_instance_subdir(root, InstanceSubdirKind::CrashReports).unwrap(),
        root.canonicalize().unwrap().join("crash-reports")
    );
    let save = world(root, "测试存档", b"map");
    fs::create_dir(save.join("region")).unwrap();
    fs::write(save.join("region/r.0.0.mca"), b"abcde").unwrap();
    fs::write(save.join("session.lock"), []).unwrap();
    fs::write(root.join("saves/loose-file"), b"x").unwrap();
    fs::create_dir(root.join("saves/.restore-staging-old")).unwrap();
    let result = list_saves(root).unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].name, "测试存档");
    assert_eq!(result[0].rel_path, Path::new("saves").join("测试存档"));
    assert_eq!(result[0].size_bytes, 8);
    assert!(result[0].has_level_dat && result[0].has_session_lock);
    assert!(result[0].modified_at.is_some());
}

#[test]
fn backs_up_restores_and_preserves_overwritten_world() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = world(root, "Original", b"backup payload");
    fs::create_dir(source.join("empty")).unwrap();
    let backup = backup_save(root, "Original", None).unwrap();
    assert!(backup
        .backup_path
        .ends_with(Path::new(".dmc/save_backups").join(&backup.file_name)));
    assert!(backup.file_name.starts_with("Original_"));
    assert_eq!(
        backup.size_bytes,
        fs::metadata(&backup.backup_path).unwrap().len()
    );
    use sha2::{Digest, Sha256};
    assert_eq!(
        backup.sha256,
        hex::encode(Sha256::digest(fs::read(&backup.backup_path).unwrap()))
    );
    let target = world(root, "Override", b"old payload");
    let outcome = restore_save(root, &backup.backup_path, "Override").unwrap();
    assert_eq!(outcome.save_path, target.canonicalize().unwrap());
    assert_eq!(
        fs::read(target.join("level.dat")).unwrap(),
        b"backup payload"
    );
    assert!(target.join("empty").is_dir());
    let previous = outcome.previous_backup.unwrap();
    let previous = restore_save(root, &previous.backup_path, "Previous").unwrap();
    assert_eq!(
        fs::read(previous.save_path.join("level.dat")).unwrap(),
        b"old payload"
    );
    assert!(previous.previous_backup.is_none());
    let custom = root.join("other-backups");
    assert_eq!(
        backup_save(root, "Original", Some(&custom))
            .unwrap()
            .backup_path
            .parent(),
        Some(custom.canonicalize().unwrap().as_path())
    );
    assert_no_staging(root);
}

#[test]
fn refuses_unapproved_deletion_and_illegal_save_names() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let target = world(root, "World", b"protect me");
    let err = delete_save(root, "World", false).unwrap_err();
    assert_eq!(err.code, ErrorCode::GuiNotConnected);
    assert_eq!(err.exit_code(), 4);
    assert!(target.is_dir());
    for name in [
        "",
        ".",
        "..",
        "../World",
        "nested/world",
        "nested\\world",
        "C:world",
        ".restore-staging-test",
    ] {
        assert_eq!(
            backup_save(root, name, None).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }
    assert!(backup_save(root, "World", Some(&target.join("nested/backup"))).is_err());
    assert!(!target.join("nested").exists());
    delete_save(root, "World", true).unwrap();
    assert!(!target.exists());
}

#[cfg(unix)]
#[test]
fn skips_internal_links_and_rejects_save_aliases_and_shortcut_escapes() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = temp.path();
    let save = world(root, "World", b"map");
    fs::write(outside.path().join("data"), b"outside").unwrap();
    symlink(outside.path(), root.join("logs")).unwrap();
    symlink(outside.path(), root.join("saves/Escape")).unwrap();
    symlink(&save, root.join("saves/Alias")).unwrap();
    symlink(&save, save.join("cycle")).unwrap();
    symlink(outside.path().join("data"), save.join("session.lock")).unwrap();
    assert_eq!(
        resolve_instance_subdir(root, InstanceSubdirKind::Logs)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    let summaries = list_saves(root).unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].size_bytes, 3);
    assert!(!summaries[0].has_session_lock);
    for name in ["Escape", "Alias"] {
        assert_eq!(
            backup_save(root, name, None).unwrap_err().code,
            ErrorCode::SandboxViolation
        );
        assert_eq!(
            delete_save(root, name, true).unwrap_err().code,
            ErrorCode::SandboxViolation
        );
    }
    let backup = backup_save(root, "World", None).unwrap();
    let restored = restore_save(root, &backup.backup_path, "Restored").unwrap();
    assert_eq!(fs::read_dir(restored.save_path).unwrap().count(), 1);
    assert!(outside.path().join("data").is_file());
}

#[test]
fn rejects_archive_escape_and_links_without_touching_existing_save() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let target = world(root, "World", b"old");
    let zip_path = root.join("incoming.zip");
    for invalid in [
        "../outside",
        "nested/../../outside",
        "/absolute",
        "C:/absolute",
        "nested\\..\\outside",
        "nested/CON",
    ] {
        zip_fixture(&zip_path, &[("level.dat", b"new"), (invalid, b"escape")]);
        assert_eq!(
            restore_save(root, &zip_path, "World").unwrap_err().code,
            ErrorCode::SandboxViolation
        );
        assert_eq!(fs::read(target.join("level.dat")).unwrap(), b"old");
        assert_no_staging(root);
    }
    let mut zip = ZipWriter::new(File::create(&zip_path).unwrap());
    zip.add_symlink("link", "../outside", SimpleFileOptions::default())
        .unwrap();
    zip.finish().unwrap();
    assert_eq!(
        restore_save(root, &zip_path, "World").unwrap_err().code,
        ErrorCode::SandboxViolation
    );
    assert_no_staging(root);
}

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
fn rejects_oversized_zip_entry_and_cleans_failed_backup() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let target = world(root, "World", b"old");
    let large = File::create(target.join("too-large")).unwrap();
    large.set_len(MAX_ZIP_BYTES + 1).unwrap();
    assert_eq!(
        backup_save(root, "World", None).unwrap_err().code,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        fs::read_dir(root.join(".dmc/save_backups"))
            .unwrap()
            .count(),
        0
    );
    let path = root.join("oversized.zip");
    zip_fixture(&path, &[("level.dat", b"new")]);
    let mut bytes = fs::read(&path).unwrap();
    let central = bytes
        .windows(4)
        .position(|part| part == b"PK\x01\x02")
        .unwrap();
    bytes[central + 24..central + 28].copy_from_slice(&(MAX_ZIP_BYTES as u32 + 1).to_le_bytes());
    fs::write(&path, bytes).unwrap();
    assert_eq!(
        restore_save(root, &path, "World").unwrap_err().code,
        ErrorCode::InvalidParams
    );
    assert_eq!(fs::read(target.join("level.dat")).unwrap(), b"old");
    assert_no_staging(root);
}

#[test]
fn rejects_zip_with_too_many_entries() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("many.zip");
    let mut zip = ZipWriter::new(File::create(&path).unwrap());
    for id in 0..=MAX_ZIP_ENTRIES {
        zip.start_file(format!("entry-{id}"), SimpleFileOptions::default())
            .unwrap();
    }
    zip.finish().unwrap();
    assert_eq!(
        restore_save(temp.path(), &path, "World").unwrap_err().code,
        ErrorCode::InvalidParams
    );
    assert!(!temp.path().join("saves").exists());
}

#[test]
fn rejects_duplicate_central_directory_names_before_extraction() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("duplicate.zip");
    zip_fixture(&path, &[("first", b"old"), ("other", b"new")]);
    let mut bytes = fs::read(&path).unwrap();
    let second = bytes
        .windows(4)
        .rposition(|chunk| chunk == b"PK\x01\x02")
        .unwrap();
    bytes[second + 46..second + 51].copy_from_slice(b"first");
    fs::write(&path, bytes).unwrap();
    assert_eq!(
        restore_save(temp.path(), &path, "World").unwrap_err().code,
        ErrorCode::InvalidParams
    );
    assert!(!temp.path().join("saves").exists());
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
