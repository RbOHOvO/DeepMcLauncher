//! Instance creation, snapshot recovery and guarded mutation tests.

use super::journal::{snapshot, ARCHIVE};
use super::*;
use crate::types::{GameSpec, LoaderKind};

fn setup() -> (tempfile::TempDir, InstanceStore, InstanceConfig) {
    let temp = tempfile::tempdir().unwrap();
    let p = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    p.ensure_app_dirs().unwrap();
    let db = Arc::new(AppDb::open(p.db_path()).unwrap());
    let store = InstanceStore::new(p, db).unwrap();
    let config = InstanceConfig::new(
        "inst_A",
        "Plant",
        "now",
        GameSpec {
            mc_version: "1.21.1".into(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
        },
    );
    (temp, store, config)
}

#[tokio::test]
async fn lifecycle_handles_imports_and_stale_edits() {
    let (_temp, store, mut cfg) = setup();
    store.create_instance(&cfg).await.unwrap();
    assert!(store.create_instance(&cfg).await.is_err());
    let instances = store.paths.instances_dir();
    fs::create_dir(instances.join("orphan")).unwrap();
    let mut imported = cfg.clone();
    imported.id = "inst_B".into();
    fs::create_dir(instances.join(&imported.id)).unwrap();
    fs::write(
        instances.join(&imported.id).join(CONFIG),
        toml::to_string(&imported).unwrap(),
    )
    .unwrap();
    assert_eq!(
        store.list_instances().unwrap(),
        [cfg.clone(), imported.clone()]
    );
    store.save_instance_atomic(&mut imported).await.unwrap();
    let mut stale = cfg.clone();
    cfg.name = "Updated name".into();
    store.save_instance_atomic(&mut cfg).await.unwrap();
    assert_eq!(cfg.mutation_rev, 1);
    assert_eq!(store.load_instance(&cfg.id).unwrap(), cfg);
    assert_eq!(
        store
            .save_instance_atomic(&mut stale)
            .await
            .unwrap_err()
            .code,
        ErrorCode::CloneBaseConflict
    );
    assert_eq!(stale.mutation_rev, 0);
    store.db.insert_run_starting("run", &cfg.id, None).unwrap();
    assert_eq!(
        store.save_instance_atomic(&mut cfg).await.unwrap_err().code,
        ErrorCode::InstanceBusy
    );
    assert_eq!(
        store.delete_instance_dir(&cfg.id).await.unwrap_err().code,
        ErrorCode::InstanceBusy
    );
    store.db.mark_run_exited("run").unwrap();
    store.delete_instance_dir(&cfg.id).await.unwrap();
    assert_eq!(store.list_instances().unwrap(), [imported]);
    assert!(instances.join("orphan").is_dir());
}

#[tokio::test]
async fn recovery_preserves_unknown_content_and_verifies_backup_before_rollback() {
    let (_temp, store, mut cfg) = setup();
    store.create_instance(&cfg).await.unwrap();
    let instance = store.dir(&cfg.id).unwrap();
    let meta = instance.ensure_child(".dmc").unwrap();
    let old = instance
        .read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)
        .unwrap();
    cfg.name = "Changed".into();
    cfg.mutation_rev += 1;
    let new = toml::to_string(&cfg).unwrap();
    let journal = snapshot(&meta, 0, &old, new.as_bytes()).unwrap();
    meta.replace(PENDING, &serde_json::to_vec(&journal).unwrap())
        .unwrap();
    assert_eq!(
        store.save_instance_atomic(&mut cfg).await.unwrap_err().code,
        ErrorCode::InstanceBusy
    );
    instance.replace(CONFIG, b"player edit").unwrap();
    assert_eq!(
        store
            .recover_instance_config(&cfg.id)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    assert_eq!(
        instance
            .read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)
            .unwrap(),
        b"player edit"
    );
    instance.replace(CONFIG, new.as_bytes()).unwrap();
    let snapshots = Rc::new(meta.child("snapshots").unwrap());
    let snap = snapshots.child(&journal.pre_snapshot_id).unwrap();
    let archive = snap.read_bounded(ARCHIVE, MAX_INSTANCE_TOML_BYTES).unwrap();
    snap.replace(ARCHIVE, b"damaged").unwrap();
    assert_eq!(
        store
            .recover_instance_config(&cfg.id)
            .await
            .unwrap_err()
            .code,
        ErrorCode::RollbackMissingFiles
    );
    assert_eq!(
        instance
            .read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)
            .unwrap(),
        new.as_bytes()
    );
    snap.replace(ARCHIVE, &archive).unwrap();
    assert!(store.recover_instance_config(&cfg.id).await.unwrap());
    assert_eq!(
        instance
            .read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)
            .unwrap(),
        old
    );
    assert!(!store.recover_instance_config(&cfg.id).await.unwrap());
}

#[cfg(unix)]
#[tokio::test]
async fn instance_and_metadata_links_cannot_redirect_edits() {
    let (temp, store, mut cfg) = setup();
    store.create_instance(&cfg).await.unwrap();
    let dir = store.paths.instances_dir().join(&cfg.id);
    let outside = temp.path().join("external");
    fs::create_dir(&outside).unwrap();
    fs::rename(dir.join(".dmc"), dir.join(".original")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join(".dmc")).unwrap();
    assert!(store.save_instance_atomic(&mut cfg).await.is_err());
    assert!(store.delete_instance_dir(&cfg.id).await.is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    let alias = store.paths.instances_dir().join("alias");
    std::os::unix::fs::symlink(&dir, alias).unwrap();
    assert!(store.delete_instance_dir("alias").await.is_err());
    assert!(dir.is_dir());
}

#[tokio::test]
async fn fingerprint_cas_detects_manual_toml_edits_and_pending_op_is_queryable() {
    let (_temp, store, cfg) = setup();
    store.create_instance(&cfg).await.unwrap();
    assert!(!store.has_pending_op(&cfg.id).unwrap());
    store.require_no_pending_op(&cfg.id).unwrap();

    let (mut editor_copy, baseline_fp) = store.load_instance_with_fingerprint(&cfg.id).unwrap();
    // Simulate a manual edit to instance.toml that leaves mutation_rev = 0 unchanged.
    let toml_path = store.paths.instances_dir().join(&cfg.id).join(CONFIG);
    let mut manual = editor_copy.clone();
    manual.name = "Hand Edited By Player".into();
    fs::write(&toml_path, toml::to_string_pretty(&manual).unwrap()).unwrap();

    editor_copy.name = "Stale UI Window Save".into();
    let err = store
        .save_instance_with_fingerprint(&mut editor_copy, Some(&baseline_fp))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::CloneBaseConflict);
    assert_eq!(editor_copy.mutation_rev, 0);
    assert_eq!(
        store.load_instance(&cfg.id).unwrap().name,
        "Hand Edited By Player"
    );

    // Reloading fresh fingerprint allows saving cleanly.
    let (mut fresh, fresh_fp) = store.load_instance_with_fingerprint(&cfg.id).unwrap();
    fresh.group = "Survival".into();
    let next_fp = store
        .save_instance_with_fingerprint(&mut fresh, Some(&fresh_fp))
        .await
        .unwrap();
    assert_eq!(fresh.mutation_rev, 1);
    assert_ne!(next_fp, fresh_fp);

    // Simulate residual pending_op.json blocking launch checks (A2).
    let pending_path = store
        .paths
        .instances_dir()
        .join(&cfg.id)
        .join(".dmc")
        .join(PENDING);
    fs::write(&pending_path, b"{}").unwrap();
    assert!(store.has_pending_op(&cfg.id).unwrap());
    assert_eq!(
        store.require_no_pending_op(&cfg.id).unwrap_err().code,
        ErrorCode::InstanceBusy
    );
}

#[test]
fn unsupported_schema_takes_precedence_over_unknown_field_types() {
    let bytes = b"schema_version = 9\nid = 42";
    let error = journal::decode(bytes, "inst_future").unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidParams);
    assert_eq!(
        error.message,
        "Unsupported instance.toml schema_version 9 (supported: 1..=1)"
    );
}

#[tokio::test]
async fn fault_tolerant_listing_future_schema_and_interrupted_deletion_recovery() {
    let (_temp, store, cfg) = setup();
    store.create_instance(&cfg).await.unwrap();
    let instances_dir = store.paths.instances_dir();

    // Broken instance #1: invalid TOML syntax.
    fs::create_dir(instances_dir.join("inst_broken")).unwrap();
    fs::write(instances_dir.join("inst_broken").join(CONFIG), b"[[bad").unwrap();

    // Broken instance #2: future schema_version = 9 (A12).
    let future_raw = "schema_version = 9\nid = \"inst_future\"\nname = \"Future\"\ncreated_at = \"now\"\n[game]\nmc_version = \"1.21.1\"\nloader = \"vanilla\"\n";
    fs::create_dir(instances_dir.join("inst_future")).unwrap();
    fs::write(instances_dir.join("inst_future").join(CONFIG), future_raw).unwrap();
    assert_eq!(
        store.load_instance("inst_future").unwrap_err().code,
        ErrorCode::InvalidParams
    );

    // Fault-tolerant listing returns healthy `inst_A` plus both diagnostics (A13).
    let outcome = store.list_instances_with_diagnostics().unwrap();
    assert_eq!(outcome.instances, vec![cfg.clone()]);
    assert_eq!(outcome.broken.len(), 2);
    assert_eq!(outcome.broken[0].directory_name, "inst_broken");
    assert_eq!(outcome.broken[1].directory_name, "inst_future");

    // Simulate an interrupted deletion leaving `.deleting-<uuid>` (with a read-only file) + `.json` marker (A11).
    let tomb_uuid = Uuid::new_v4();
    let (tomb_dir, marker_name) = tombstone_names(tomb_uuid);
    let tomb_path = instances_dir.join(&tomb_dir);
    fs::create_dir_all(tomb_path.join("saves")).unwrap();
    let ro_file = tomb_path.join("saves/lock.dat");
    fs::write(&ro_file, b"locked").unwrap();
    let mut perms = fs::metadata(&ro_file).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro_file, perms).unwrap();

    let marker = PendingInstanceDeletion {
        identity: None,
        tomb_dir: tomb_dir.clone(),
        original_id: "inst_old_deleted".into(),
        created_at: "2026-11-25T00:00:00Z".into(),
    };
    fs::write(
        instances_dir.join(&marker_name),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();

    let cleaned = store.recover_pending_deletions_async().await.unwrap();
    assert_eq!(cleaned, 1);
    assert!(!tomb_path.exists());
    assert!(!instances_dir.join(&marker_name).exists());

    // Running clone (`is_clone = 1`) allows formal `save_instance_atomic` but blocks `delete_instance_dir`.
    let mut live_formal = store.load_instance(&cfg.id).unwrap();
    store
        .db
        .insert_run_starting("run_clone_guard", &cfg.id, Some("clone_guard_01"))
        .unwrap();
    live_formal.name = "Saved While Clone Running".into();
    store.save_instance_atomic(&mut live_formal).await.unwrap();
    assert_eq!(live_formal.mutation_rev, 1);
    assert_eq!(
        store.delete_instance_dir(&cfg.id).await.unwrap_err().code,
        ErrorCode::InstanceBusy
    );
    assert!(instances_dir.join(&cfg.id).is_dir());

    store.db.mark_run_exited("run_clone_guard").unwrap();
    store.delete_instance_dir(&cfg.id).await.unwrap();
    assert!(!instances_dir.join(&cfg.id).exists());
}

#[tokio::test]
async fn startup_save_recovery_queries_only_for_journals_and_waits_for_idle() -> DmcResult<()> {
    let (_temp, store, mut config) = setup();
    config.id = "startup_recovery_check".into();
    store.create_instance(&config).await?;
    let conn = rusqlite::Connection::open(store.paths.db_path())?;
    // 查询故障只在发现日志时可见，直接验证无日志路径不会访问 active_runs。
    conn.execute_batch("ALTER TABLE active_runs RENAME TO unavailable")?;
    store.recover_journals_on_open()?;

    let root = store.paths.instances_dir().join(&config.id);
    let journal = root.join(".dmc/pending_save_restore.json");
    let id = ulid::Ulid::new();
    fs::create_dir_all(journal.parent().unwrap())?;
    fs::write(
        &journal,
        serde_json::to_vec(&serde_json::json!({
            "world_name": "World",
            "staged_name": format!(".restore-staging-{id}"),
            "displaced_name": format!(".restore-previous-{id}"),
            "phase": "Staging"
        }))?,
    )?;
    assert!(store.recover_journals_on_open().is_err());
    conn.execute_batch("ALTER TABLE unavailable RENAME TO active_runs")?;
    store.db.insert_run_starting("live", &config.id, None)?;
    store.recover_journals_on_open()?;
    assert!(journal.is_file());
    let pid = std::process::id();
    let started = crate::mc::query_proc_start_time_ns(pid).expect("current process start time");
    store.db.mark_run_running("live", pid, started)?;
    store.recover_journals_on_open()?;
    assert!(journal.is_file());

    store.db.mark_run_exited("live")?;
    let guard = InstanceLockManager.acquire(&config.id).await?;
    store.recover_journals_on_open()?;
    assert!(journal.is_file());
    drop(guard);
    store.recover_journals_on_open()?;
    assert!(!journal.exists());
    Ok(())
}

#[tokio::test]
async fn deletion_approval_cannot_remove_recreated_identical_instance() {
    let (_temp, store, cfg) = setup();
    store.create_instance(&cfg).await.unwrap();
    let old = store.capture_identity(&cfg.id).unwrap();
    store.delete_instance_dir(&cfg.id).await.unwrap();
    store.create_instance(&cfg).await.unwrap();
    let err = store
        .delete_instance_checked(&cfg.id, &old)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(store.load_instance(&cfg.id).unwrap(), cfg);
}

#[tokio::test]
async fn open_rolls_back_an_idle_ordinary_pending_journal() -> DmcResult<()> {
    use crate::storage::{write_pending_op, PendingOpItem, PendingOpJournal};
    let (_temp, store, mut config) = setup();
    config.id = "startup_ordinary_journal".into();
    store.create_instance(&config).await?;
    let root = store.paths.instances_dir().join(&config.id);
    fs::create_dir_all(root.join("config"))?;
    fs::write(root.join("config/partial.txt"), b"partial")?;
    write_pending_op(
        &root,
        &PendingOpJournal {
            pre_snapshot_id: "test".into(),
            op_kind: "workspace_write".into(),
            created_at: 1,
            items: vec![PendingOpItem {
                rel_path: "config/partial.txt".into(),
                existed_before: false,
                old_backup_ref: None,
                old_sha256: None,
                expected_new_sha256: Some(fingerprint(b"partial")),
            }],
        },
    )?;
    let _core = crate::AppCore::open(store.paths.clone())?;
    assert!(!root.join(".dmc/pending_op.json").exists());
    assert!(!root.join("config/partial.txt").exists());
    Ok(())
}

#[tokio::test]
async fn oversized_initial_config_is_rejected_before_publication() {
    let (_dir, store, mut cfg) = setup();
    cfg.name = "x".repeat(MAX_INSTANCE_TOML_BYTES as usize);
    assert_eq!(
        store.create_instance(&cfg).await.unwrap_err().code,
        ErrorCode::InvalidParams
    );
    assert_eq!(store.paths.instances_dir().read_dir().unwrap().count(), 0);
}
