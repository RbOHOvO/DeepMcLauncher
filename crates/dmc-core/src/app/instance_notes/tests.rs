//! Regression coverage for bound workspace access, project note transactions and conditional undo.

use std::fs;
use std::path::PathBuf;

use super::*;
use crate::storage::FsPaths;
use crate::{GameSpec, InstanceConfig, LoaderKind};
use tempfile::TempDir;

const ID: &str = "pack";

async fn fixture() -> (TempDir, AppCore, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let core = AppCore::open(FsPaths::from_roots(temp.path().join("app"), &data)).unwrap();
    core.create_instance(&InstanceConfig::new(
        ID,
        "Pack",
        "2026-01-01",
        GameSpec {
            mc_version: "1.20.1".into(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
        },
    ))
    .await
    .unwrap();
    (temp, core, data.join("instances").join(ID))
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_rejects_symlinked_instances_for_all_operations() {
    let (temp, core, root) = fixture().await;
    let instances = root.parent().unwrap();
    let external = temp.path().join("external");
    fs::rename(instances, &external).unwrap();
    fs::write(external.join(ID).join("options.txt"), "private\n").unwrap();
    std::os::unix::fs::symlink(&external, instances).unwrap();
    let errors = [
        core.workspace_read(ID, "options.txt", 0, 1, None)
            .await
            .unwrap_err(),
        core.workspace_search(ID, "options.txt", "private", false, 10, 10)
            .await
            .unwrap_err(),
        core.workspace_list(ID, "config").await.unwrap_err(),
        core.workspace_write(ID, "options.txt", "changed")
            .await
            .unwrap_err(),
        core.read_instance_notes_checked(ID, 100).await.unwrap_err(),
    ];
    for err in errors {
        assert_eq!(err.code, ErrorCode::SandboxViolation);
    }
    assert_eq!(
        fs::read_to_string(external.join(ID).join("options.txt")).unwrap(),
        "private\n"
    );
}

#[tokio::test]
async fn workspace_masks_multiline_secret_before_pagination_and_search() {
    let (_temp, core, root) = fixture().await;
    fs::write(
        root.join("options.txt"),
        "intro\nneedle first-half\nsecond-half needle\nlast needle\n",
    )
    .unwrap();
    core.redactor()
        .register("credential", "first-half\nsecond-half");
    let marker = "<REDACTED:credential>";
    for (offset, expected) in [
        (1, format!("needle {marker}\n")),
        (2, format!("{marker} needle\n")),
    ] {
        assert_eq!(
            core.workspace_read(ID, "options.txt", offset, 1, None)
                .await
                .unwrap(),
            expected
        );
    }
    let hits = core
        .workspace_search(ID, "options.txt", "needle", false, 5, 5)
        .await
        .unwrap();
    assert_eq!(
        hits.iter().map(|h| h.line_number).collect::<Vec<_>>(),
        [2, 3, 4]
    );
    assert!(hits.iter().all(|h| !h.text.contains("half")));
    assert!(core
        .workspace_search(ID, "options.txt", "first-half", false, 5, 5)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn notes_read_hashes_full_raw_document_and_reports_truncation_and_redaction() {
    let (_temp, core, root) = fixture().await;
    assert_eq!(
        core.read_instance_notes_checked(ID, 8)
            .await
            .unwrap()
            .sha256,
        None
    );
    let raw = "start 界 hidden-first\nhidden-last end";
    fs::write(root.join(NOTES), raw).unwrap();
    core.redactor()
        .register("test", "hidden-first\nhidden-last");
    let short = core.read_instance_notes_checked(ID, 8).await.unwrap();
    assert_eq!(short.total_bytes, raw.len() as u64);
    assert_eq!(short.sha256, Some(compute_toml_fingerprint(raw.as_bytes())));
    assert!(short.truncated && short.contains_redactions);
    assert_eq!(short.content, "start ");
    let full = core.read_instance_notes_checked(ID, 1024).await.unwrap();
    assert_eq!(full.sha256, short.sha256);
    assert_eq!(full.content, "start 界 <REDACTED:test> end");
    assert!(!full.truncated && full.contains_redactions);
}

#[tokio::test]
async fn notes_transaction_checks_digest_and_advances_revision_with_recoverable_snapshot() {
    let (_temp, core, root) = fixture().await;
    let created = core
        .write_instance_notes_transactional(ID, Some("v1"), None, "create")
        .await
        .unwrap();
    assert_eq!((created.before_rev, created.after_rev), (0, 1));
    assert_eq!(created.changed_files, [NOTES]);
    assert!(created.snapshot_id.is_some());
    let observed = core.read_instance_notes_checked(ID, 1).await.unwrap();
    fs::write(root.join(NOTES), "v2").unwrap();
    assert_eq!(
        core.write_instance_notes_transactional(ID, None, observed.sha256.as_deref(), "remove")
            .await
            .unwrap_err()
            .code,
        ErrorCode::CloneBaseConflict
    );
    assert_eq!(core.load_instance(ID).unwrap().mutation_rev, 1);
    let current = core.read_instance_notes_checked(ID, 64).await.unwrap();
    let removed = core
        .write_instance_notes_transactional(ID, None, current.sha256.as_deref(), "remove")
        .await
        .unwrap();
    assert_eq!((removed.before_rev, removed.after_rev), (1, 2));
    assert_eq!(removed.changed_files, [NOTES]);
    assert!(!root.join(NOTES).exists());
    assert!(!root.join(".dmc/pending_op.json").exists());
    let snapshot = removed.snapshot_id.unwrap();
    assert_eq!(
        core.snapshot_entry_fingerprint(ID, &snapshot, NOTES)
            .await
            .unwrap(),
        current.sha256
    );
    core.rollback_instance_snapshot_checked(ID, &snapshot, false, Some(2))
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(root.join(NOTES)).unwrap(), "v2");
}

#[tokio::test]
async fn notes_transaction_excludes_active_runs_and_pending_operations() {
    let (_temp, core, root) = fixture().await;
    let db = core.db().unwrap();
    db.insert_run_starting("run-notes", ID, None).unwrap();
    assert_eq!(
        core.write_instance_notes_transactional(ID, Some("blocked"), None, "edit")
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    db.mark_run_exited("run-notes").unwrap();
    fs::write(root.join(".dmc/pending_op.json"), "{}").unwrap();
    assert_eq!(
        core.write_instance_notes_transactional(ID, Some("blocked"), None, "edit")
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    assert!(!root.join(NOTES).exists());
    assert_eq!(core.load_instance(ID).unwrap().mutation_rev, 0);
}

#[tokio::test]
async fn mod_removal_undo_rejects_revision_after_an_intervening_edit() {
    let (_temp, core, root) = fixture().await;
    let jar = root.join("mods/example.jar");
    fs::write(&jar, b"mod").unwrap();
    let removed = core
        .remove_instance_mod(ID, "example.jar", false)
        .await
        .unwrap();
    let snapshot = removed.pre_snapshot_id.unwrap();
    core.workspace_write(ID, "options.txt", "keep my edit")
        .await
        .unwrap();
    let stale = core
        .rollback_instance_snapshot_checked(ID, &snapshot, false, Some(removed.mutation_rev))
        .await
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::CloneBaseConflict);
    assert!(!jar.exists());
    assert_eq!(
        fs::read_to_string(root.join("options.txt")).unwrap(),
        "keep my edit"
    );
    core.rollback_instance_snapshot(ID, &snapshot, false)
        .await
        .unwrap();
    assert_eq!(fs::read(jar).unwrap(), b"mod");
}
