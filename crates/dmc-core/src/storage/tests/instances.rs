//! Instance creation, snapshot recovery and guarded mutation tests.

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
    let old = instance.read(CONFIG).unwrap();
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
    assert_eq!(instance.read(CONFIG).unwrap(), b"player edit");
    instance.replace(CONFIG, new.as_bytes()).unwrap();
    let snapshots = Rc::new(meta.child("snapshots").unwrap());
    let snap = snapshots.child(&journal.pre_snapshot_id).unwrap();
    let archive = snap.read(ARCHIVE).unwrap();
    snap.replace(ARCHIVE, b"damaged").unwrap();
    assert_eq!(
        store
            .recover_instance_config(&cfg.id)
            .await
            .unwrap_err()
            .code,
        ErrorCode::RollbackMissingFiles
    );
    assert_eq!(instance.read(CONFIG).unwrap(), new.as_bytes());
    snap.replace(ARCHIVE, &archive).unwrap();
    assert!(store.recover_instance_config(&cfg.id).await.unwrap());
    assert_eq!(instance.read(CONFIG).unwrap(), old);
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
