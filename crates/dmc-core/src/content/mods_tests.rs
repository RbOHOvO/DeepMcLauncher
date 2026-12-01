//! 纯规则门禁与本地实例文件事务的离线夹具。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use super::*;
use crate::app::AppCore;
use crate::content::inspector::VersionRange;
use crate::content::search::{ModrinthClient, ModrinthFile, ModrinthVersion};
use crate::content::{Change, Mutation, Replacement};
use crate::error::ErrorCode;
use crate::storage::{compute_toml_fingerprint, FsPaths};
use crate::types::{GameSpec, InstanceConfig, LoaderKind};

const MC: &str = "1.21.1";
const ID: &str = "m2_fixture";

fn file(name: &str, sha: &str) -> ModrinthFile {
    ModrinthFile {
        filename: name.into(),
        url: format!("https://cdn.modrinth.com/data/archive/{name}"),
        primary: true,
        size: 1,
        hashes: BTreeMap::from([("sha512".into(), sha.into())]),
    }
}

fn version(
    project: &str,
    id: &str,
    number: &str,
    date: &str,
    file: ModrinthFile,
) -> ModrinthVersion {
    ModrinthVersion {
        id: id.into(),
        project_id: project.into(),
        version_number: number.into(),
        date_published: date.into(),
        game_versions: vec![MC.into()],
        loaders: vec!["fabric".into()],
        files: vec![file],
        source: "modrinth".into(),
        third_party_download_allowed: true,
        website_url: None,
    }
}

fn candidate(project: &str, slug: &str, number: &str, day: u8) -> CandidateVersionMatch {
    CandidateVersionMatch {
        slug: slug.into(),
        mod_ids: Vec::new(),
        version: version(
            project,
            &format!("{project}-{day}"),
            number,
            &format!("2025-01-{day:02}T00:00:00Z"),
            file("candidate.jar", &"a".repeat(128)),
        ),
    }
}

#[test]
fn dependency_gate_deduplicates_projects_and_rejects_ambiguous_or_unverified() {
    let range = VersionRange::parse_semver(">=1.0.0 <2.0.0").unwrap();
    let first = candidate("one", "dep-test", "1.1.0", 10);
    let newest = candidate("one", "dep-test", "1.8.0", 11);
    let too_new = candidate("two", "dep_test", "2.0.0", 12);
    let decide = |candidates: &[CandidateVersionMatch]| {
        evaluate_missing_dep_candidates(
            "dep_test",
            false,
            Some(&range),
            LoaderKind::Fabric,
            MC,
            candidates,
        )
    };
    match decide(&[first.clone(), newest.clone(), too_new]) {
        MissingDepDecision::Ready(item) => assert_eq!(item.candidate, newest),
        other => panic!("unexpected decision {other:?}"),
    }
    let mut second = candidate("two", "different-slug", "1.8.0", 12);
    second.mod_ids.push("dep_test".into());
    let all = [first.clone(), second];
    let MissingDepDecision::Ambiguous(evidence) = decide(&all) else {
        panic!("expected ambiguity");
    };
    assert_eq!(evidence.candidates, all);
    assert!(matches!(
        evaluate_missing_dep_candidates(
            "dep_test",
            false,
            None,
            LoaderKind::Fabric,
            MC,
            std::slice::from_ref(&first),
        ),
        MissingDepDecision::Ambiguous(_)
    ));
    assert!(matches!(
        evaluate_missing_dep_candidates(
            "java",
            false,
            Some(&range),
            LoaderKind::Fabric,
            MC,
            &[first],
        ),
        MissingDepDecision::SkippedVirtual
    ));
}

#[tokio::test]
async fn impossible_and_virtual_dependencies_need_no_network() {
    let mut report = crate::content::inspector::InspectionReport::default();
    for (target_mod_id, is_virtual_env) in [("java", true), ("unverified", false)] {
        report.anomalies.push(
            crate::content::inspector::InspectionAnomaly::MissingDependency {
                target_mod_id: target_mod_id.into(),
                is_virtual_env,
                required_by: vec![],
                required_ranges: vec![">2".into(), "<1".into()],
                intersected_range: None,
                alternatives: Vec::new(),
            },
        );
    }
    let client = ModrinthClient::with_base_url(reqwest::Client::new(), "invalid local fixture");
    let plan = plan_missing_deps_zero_ai(
        &report,
        LoaderKind::Fabric,
        MC,
        &client,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(plan.skipped_virtual, ["java"]);
    assert_eq!(plan.ambiguous_or_unverified[0].mod_id, "unverified");
    assert!(plan.ready_to_install.is_empty());
}

#[test]
fn update_plan_keeps_local_only_and_requires_current_file_hash_and_project() {
    let first = "a".repeat(128);
    let second = "b".repeat(128);
    let unknown = "c".repeat(128);
    let entry = |name: &str, sha: &str| InstalledModEntry {
        file_name: name.into(),
        rel_path: format!("mods/{name}"),
        enabled: false,
        size_bytes: 1,
        sha256: String::new(),
        sha1: String::new(),
        sha512: sha.into(),
        modified_at: None,
        mod_id: None,
        display_name: None,
        version: None,
        description: None,
        authors: Vec::new(),
        icon_data_url: None,
        icon_url: None,
        mcmod_url: None,
        modrinth_url: None,
    };
    let installed = [
        entry("old.jar.disabled", &first),
        entry("same.jar.disabled", &second),
        entry("local.jar.disabled", &unknown),
    ];
    let current = version(
        "project",
        "old",
        "1.0.0",
        "2025-01-01T00:00:00Z",
        file("old.jar", &first),
    );
    let latest = version(
        "project",
        "new",
        "2.0.0",
        "2025-02-01T00:00:00Z",
        file("new.jar", &second),
    );
    let current_map = BTreeMap::from([
        (first.clone(), current.clone()),
        (second.clone(), latest.clone()),
        (unknown.clone(), current),
    ]);
    let latest_map = BTreeMap::from([(first, latest.clone()), (second, latest)]);
    let plan = compute_batch_update_plan(&installed, &current_map, &latest_map);
    assert_eq!(plan.updatable.len(), 1);
    assert_eq!(plan.updatable[0].installed, installed[0]);
    assert_eq!(plan.up_to_date, ["same.jar.disabled"]);
    assert_eq!(plan.unmatched_local, ["local.jar.disabled"]);
}

#[test]
fn newer_mod_with_multiple_non_primary_jars_needs_manual_selection() {
    let installed_sha = "a".repeat(128);
    let installed = InstalledModEntry {
        file_name: "old.jar".into(),
        rel_path: "mods/old.jar".into(),
        enabled: true,
        size_bytes: 1,
        sha256: String::new(),
        sha1: String::new(),
        sha512: installed_sha.clone(),
        modified_at: None,
        mod_id: None,
        display_name: None,
        version: None,
        description: None,
        authors: Vec::new(),
        icon_data_url: None,
        icon_url: None,
        mcmod_url: None,
        modrinth_url: None,
    };
    let current = version(
        "project",
        "old",
        "1.0.0",
        "2025-01-01T00:00:00Z",
        file("old.jar", &installed_sha),
    );
    let mut latest = version(
        "project",
        "latest",
        "2.0.0",
        "2025-02-01T00:00:00Z",
        file("first.jar", &"b".repeat(128)),
    );
    latest.files.push(file("second.jar", &"c".repeat(128)));
    for file in &mut latest.files {
        file.primary = false;
    }
    let current_by_hash = BTreeMap::from([(installed_sha.clone(), current)]);
    let plan = |latest| {
        compute_batch_update_plan(
            std::slice::from_ref(&installed),
            &current_by_hash,
            &BTreeMap::from([(installed_sha.clone(), latest)]),
        )
    };
    let ambiguous = plan(latest.clone());
    assert_eq!(ambiguous.needs_manual_selection, ["old.jar"]);
    assert!(ambiguous.updatable.is_empty());
    assert!(ambiguous.up_to_date.is_empty());

    latest.files.push(file("old.jar", &installed_sha));
    assert_eq!(plan(latest).up_to_date, ["old.jar"]);
    let legacy = serde_json::json!({"updatable": [], "unmatched_local": [], "up_to_date": []});
    assert!(serde_json::from_value::<BatchUpdatePlan>(legacy)
        .unwrap()
        .needs_manual_selection
        .is_empty());
}

async fn fixture() -> (tempfile::TempDir, AppCore, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        temp.path().join("app"),
        temp.path().join("data"),
    ))
    .unwrap();
    let config = InstanceConfig::new(
        ID,
        "M2",
        "2025-01-01T00:00:00Z",
        GameSpec {
            mc_version: MC.into(),
            loader: LoaderKind::Fabric,
            loader_version: "0.16.10".into(),
        },
    );
    core.create_instance(&config).await.unwrap();
    let root = core.instance_dir(ID).unwrap().canonicalize().unwrap();
    (temp, core, root)
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[tokio::test]
async fn mod_toggle_remove_and_rollback_share_snapshots_and_revisions() {
    let (_temp, core, root) = fixture().await;
    put(&root, "mods/a.jar", b"abc");
    put(&root, "mods/notes.txt", b"not an archive");
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("mods/a.jar"), root.join("mods/link.jar")).unwrap();
    let entries = core.list_instance_mods(ID).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].sha1, "a9993e364706816aba3e25717850c26c9cd0d89d");
    assert_eq!(entries[0].sha256, compute_toml_fingerprint(b"abc"));
    assert_eq!(entries[0].sha512.len(), 128);
    let toggle = core.toggle_instance_mod(ID, "a.jar", false).await.unwrap();
    assert_eq!(toggle.mutation_rev, 1);
    assert!(!root.join("mods/a.jar").exists());
    assert_eq!(fs::read(root.join("mods/a.jar.disabled")).unwrap(), b"abc");
    let removed = core
        .remove_instance_mod(ID, "a.jar.disabled", false)
        .await
        .unwrap();
    assert_eq!(removed.mutation_rev, 2);
    assert!(!root.join(".dmc/pending_op.json").exists());
    {
        let blobs = core.db().unwrap().list_trash_entries().unwrap();
        let moved = blobs
            .iter()
            .find(|entry| entry.original_rel_path == "mods/a.jar.disabled")
            .unwrap();
        let blob = core
            .paths()
            .unwrap()
            .data_root
            .join("trash/blobs")
            .join(&moved.blob_filename);
        let bytes = fs::read(blob).unwrap();
        assert_eq!(bytes, b"abc");
        assert_eq!(compute_toml_fingerprint(&bytes), moved.sha256);
        assert!(!moved.has_remote_source);
    }
    let snapshot = removed.pre_snapshot_id.unwrap();
    let preflight = core
        .preflight_instance_rollback(ID, &snapshot)
        .await
        .unwrap();
    assert!(preflight
        .restorable_from_trash
        .contains(&"mods/a.jar.disabled".into()));
    core.rollback_instance_snapshot(ID, &snapshot, false)
        .await
        .unwrap();
    assert_eq!(core.load_instance(ID).unwrap().mutation_rev, 3);
    assert_eq!(fs::read(root.join("mods/a.jar.disabled")).unwrap(), b"abc");
}

#[tokio::test]
async fn busy_and_unsafe_writes_leave_instance_unchanged() {
    let (_temp, core, root) = fixture().await;
    put(&root, "mods/a.jar", b"abc");
    let code = core
        .toggle_instance_mod(ID, "../a.jar", false)
        .await
        .unwrap_err()
        .code;
    assert_eq!(code, ErrorCode::InvalidParams);
    core.db()
        .unwrap()
        .insert_run_starting("run-busy", ID, None)
        .unwrap();
    let code = core
        .remove_instance_mod(ID, "a.jar", false)
        .await
        .unwrap_err()
        .code;
    assert_eq!(code, ErrorCode::InstanceBusy);
    assert_eq!(
        core.workspace_write(ID, "config/options.txt", "x")
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    core.db().unwrap().mark_run_exited("run-busy").unwrap();
    put(&root, ".dmc/pending_op.json", b"{}");
    assert_eq!(
        core.remove_instance_mod(ID, "a.jar", false)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    assert_eq!(core.load_instance(ID).unwrap().mutation_rev, 0);
    assert_eq!(fs::read(root.join("mods/a.jar")).unwrap(), b"abc");
}

#[tokio::test]
async fn verified_install_and_interrupted_batch_restore_original_content() {
    let (temp, core, root) = fixture().await;
    let source = temp.path().join("test.jar");
    fs::write(&source, b"new").unwrap();
    put(&root, "mods/a.jar", b"old");
    let db = core.db().unwrap();
    let snapshots = core.snapshot_manager();
    let trash = core.trash_store().unwrap();
    let bad_hash = "0".repeat(64);
    let guard = core
        .instance_locks()
        .acquire_for_write(ID, db)
        .await
        .unwrap();
    assert_eq!(
        install_verified_mod_file(
            &root, ID, "a.jar", &source, &bad_hash, None, &snapshots, &trash, db
        )
        .unwrap_err()
        .code,
        ErrorCode::HashMismatch
    );
    let first = install_verified_mod_file(
        &root,
        ID,
        "a.jar",
        &source,
        &compute_toml_fingerprint(b"new"),
        None,
        &snapshots,
        &trash,
        db,
    )
    .unwrap();
    assert_eq!(first.mutation_rev, 1);
    let context = Mutation {
        root: &root,
        id: ID,
        snapshots: &snapshots,
        trash: &trash,
        db,
    };
    let changes = vec![
        Change {
            rel: "mods/a.jar".into(),
            old: Some(compute_toml_fingerprint(b"new")),
            new: None,
            remote: None,
        },
        Change {
            rel: "mods/b.jar".into(),
            old: None,
            new: Some(Replacement::File(source, bad_hash)),
            remote: None,
        },
    ];
    assert_eq!(
        context
            .commit("test_interruption", changes)
            .unwrap_err()
            .code,
        ErrorCode::HashMismatch
    );
    assert!(!root.join("mods/a.jar").exists());
    drop(guard);
    assert!(matches!(
        core.recover_instance_pending_op(ID).await.unwrap(),
        crate::storage::PendingOpRecoveryOutcome::Recovered { .. }
    ));
    assert_eq!(fs::read(root.join("mods/a.jar")).unwrap(), b"new");
    assert!(!root.join(".dmc/pending_op.json").exists());
    assert_eq!(core.load_instance(ID).unwrap().mutation_rev, 1);
}

#[tokio::test]
async fn workspace_revisions_and_log_redaction_and_l3_save_gate() {
    let (_temp, core, root) = fixture().await;
    core.workspace_write(ID, "config/text.txt", "older")
        .await
        .unwrap();
    core.workspace_edit(ID, "config/text.txt", "older", "newer")
        .await
        .unwrap();
    assert_eq!(
        core.workspace_read(ID, "config/text.txt", 0, 1, None)
            .await
            .unwrap(),
        "newer"
    );
    core.workspace_delete(ID, "config/text.txt").await.unwrap();
    assert_eq!(core.load_instance(ID).unwrap().mutation_rev, 3);
    assert_eq!(
        core.workspace_write(ID, "../instance.toml", "x")
            .await
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    core.redactor().register("fixture", "private-fixture-value");
    put(
        &root,
        ".dmc/game_logs/session.log",
        b"first\nsecond\nprivate-fixture-value\n",
    );
    let logs = core.read_run_log(ID, "session", 2).await.unwrap();
    assert_eq!(logs, ["second", "<REDACTED:fixture>"]);
    assert!(core.read_run_log(ID, "../session", 2).await.is_err());
    put(&root, "saves/test/level.dat", b"world");
    assert_eq!(
        core.delete_instance_save(ID, "test", false)
            .await
            .unwrap_err()
            .code,
        ErrorCode::GuiNotConnected
    );
    let backup = core.backup_instance_save(ID, "test").await.unwrap();
    core.delete_instance_save(ID, "test", true).await.unwrap();
    core.restore_instance_save(ID, &backup.backup_path, "test")
        .await
        .unwrap();
    assert_eq!(
        fs::read(root.join("saves/test/level.dat")).unwrap(),
        b"world"
    );
}

#[tokio::test]
async fn crash_facade_maps_stack_frames_and_exports_redacted_bundle() {
    use std::io::{Read, Write};
    use zip::write::SimpleFileOptions;

    let (temp, core, root) = fixture().await;
    fs::create_dir_all(root.join("mods")).unwrap();
    let mut jar = zip::ZipWriter::new(fs::File::create(root.join("mods/fixture.jar")).unwrap());
    jar.start_file("fabric.mod.json", SimpleFileOptions::default())
        .unwrap();
    jar.write_all(
        br#"{"schemaVersion":1,"id":"fixture_mod","version":"1.0.0","name":"Fixture Mod"}"#,
    )
    .unwrap();
    jar.start_file("fixture/example/Crash.class", SimpleFileOptions::default())
        .unwrap();
    jar.write_all(b"placeholder").unwrap();
    jar.finish().unwrap();

    core.redactor().register("fixture", "private-crash-fixture");
    put(
        &root,
        "logs/latest.log",
        b"java.lang.IllegalStateException: private-crash-fixture
  at fixture.example.Crash.run(Crash.java:42)
",
    );
    let report = core
        .analyze_instance_crash(ID, Some(1), None, None)
        .await
        .unwrap();
    assert_eq!(report.suspect_mods[0].mod_id, "fixture_mod");
    let path = temp.path().join("crash.zip");
    core.export_instance_crash_bundle(ID, None, Some(1), &path)
        .await
        .unwrap();
    let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    for name in [
        "summary.txt",
        "mods_list.txt",
        "instance_safe.toml",
        "crash_and_logs/logs/latest.log",
    ] {
        let mut entry = archive.by_name(name).unwrap();
        let mut text = String::new();
        entry.read_to_string(&mut text).unwrap();
        assert!(!text.contains("private-crash-fixture"));
        if name.ends_with("latest.log") {
            assert!(text.contains("<REDACTED:fixture>"));
        }
    }
}

#[tokio::test]
async fn kubejs_and_project_md_commits_keep_trash_clean_and_mod_source_survives_eviction() {
    let (temp, core, root) = fixture().await;
    core.workspace_write(ID, "kubejs/server_scripts/main.js", "v1")
        .await
        .unwrap();
    core.workspace_write(ID, ".dmc/PROJECT.md", "# Blueprint v1")
        .await
        .unwrap();
    let baseline = core.create_instance_snapshot(ID).await.unwrap();
    core.workspace_edit(ID, "kubejs/server_scripts/main.js", "v1", "v2")
        .await
        .unwrap();
    core.workspace_delete(ID, ".dmc/PROJECT.md").await.unwrap();
    // Archived config/kubejs/PROJECT.md mutations must use configs.tar.zst, never polluting trash_entries.
    assert!(core.db().unwrap().list_trash_entries().unwrap().is_empty());

    core.rollback_instance_snapshot(ID, &baseline.snapshot_id, false)
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(root.join("kubejs/server_scripts/main.js")).unwrap(),
        "v1"
    );
    assert_eq!(
        fs::read_to_string(root.join(".dmc/PROJECT.md")).unwrap(),
        "# Blueprint v1"
    );

    // Install a verified Modrinth mod, then take a manual snapshot with empty remote_hints.
    let jar = temp.path().join("sodium.jar");
    fs::write(&jar, b"sodium-binary").unwrap();
    let sha = compute_toml_fingerprint(b"sodium-binary");
    let remote_url = "https://cdn.modrinth.com/data/AANobbMI/versions/1/sodium.jar";
    {
        let db = core.db().unwrap();
        let snapshots = core.snapshot_manager();
        let trash = core.trash_store().unwrap();
        let _guard = core
            .instance_locks()
            .acquire_for_write(ID, db)
            .await
            .unwrap();
        install_verified_mod_file(
            &root,
            ID,
            "sodium.jar",
            &jar,
            &sha,
            Some(remote_url),
            &snapshots,
            &trash,
            db,
        )
        .unwrap();
    }
    let manual = core.create_instance_snapshot(ID).await.unwrap();
    assert_eq!(manual.mods.len(), 1);
    assert!(manual.mods[0].has_remote_source);
    assert_eq!(manual.mods[0].remote_url.as_deref(), Some(remote_url));

    core.remove_instance_mod(ID, "sodium.jar", true)
        .await
        .unwrap();
    core.trash_store().unwrap().evict(0, 0, i64::MAX).unwrap();
    let preflight = core
        .preflight_instance_rollback(ID, &manual.snapshot_id)
        .await
        .unwrap();
    assert!(preflight.missing_local_files.is_empty());
    assert_eq!(preflight.downloadable_from_remote, ["mods/sodium.jar"]);

    // Cancelled batch apply before commit must never leave an orphan snapshot behind.
    let before_count = core.list_instance_snapshots(ID).await.unwrap().len();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let err = core
        .apply_instance_mod_updates(ID, BatchUpdatePlan::default(), cancelled)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);
    assert_eq!(
        core.list_instance_snapshots(ID).await.unwrap().len(),
        before_count
    );
}

#[cfg(unix)]
#[tokio::test]
async fn mutation_commit_rejects_symlinked_subdirectory() {
    let (temp, core, root) = fixture().await;
    let outside = temp.path().join("outside");
    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("config/linked")).unwrap();
    let snapshots = core.snapshot_manager();
    let trash = core.trash_store().unwrap();
    let context = Mutation {
        root: &root,
        id: ID,
        snapshots: &snapshots,
        trash: &trash,
        db: core.db().unwrap(),
    };
    let err = context
        .commit(
            "test",
            vec![Change {
                rel: "config/linked/added.toml".into(),
                old: None,
                new: Some(Replacement::Bytes(b"never written".to_vec())),
                remote: None,
            }],
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::SandboxViolation);
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    assert_eq!(core.load_instance(ID).unwrap().mutation_rev, 0);
}

#[tokio::test]
async fn mod_mutation_reports_lock_verified_before_fingerprints() {
    let (_temp, core, root) = fixture().await;
    let rel = "mods/a.jar";
    put(&root, rel, b"old");
    let first = core.toggle_instance_mod(ID, "a.jar", false).await.unwrap();
    assert_eq!(
        first.before_fingerprints,
        BTreeMap::from([
            (rel.to_owned(), Some(compute_toml_fingerprint(b"old"))),
            ("mods/a.jar.disabled".to_owned(), None),
        ]),
    );
    let no_change = core
        .toggle_instance_mod(ID, "a.jar.disabled", false)
        .await
        .unwrap();
    assert!(no_change.before_fingerprints.is_empty());
}

#[path = "mods_selective_tests.rs"]
mod selective;

pub(super) fn record_installed_hash() {
    selective::HASHED.set(selective::HASHED.get() + 1);
}

#[test]
fn matching_project_without_a_primary_file_still_blocks_automatic_resolution() {
    let ready = candidate("a", "dep", "1.1.0", 1);
    let mut ambiguous = candidate("b", "dep", "1.2.0", 2);
    ambiguous.version.files[0].primary = false;
    let mut other = ambiguous.version.files[0].clone();
    other.filename = "other.jar".into();
    ambiguous.version.files.push(other);
    let range = VersionRange::parse_semver(">=1.0.0").unwrap();
    let result = evaluate_missing_dep_candidates(
        "dep",
        false,
        Some(&range),
        LoaderKind::Fabric,
        MC,
        &[ready, ambiguous],
    );
    assert!(
        matches!(result, MissingDepDecision::Ambiguous(ref item) if item.reason == "多个项目同时匹配模组标识")
    );
}
