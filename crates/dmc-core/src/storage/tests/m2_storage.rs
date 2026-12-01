//! M2 存储、快照、回收区与工作区的回归测试。

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use tempfile::TempDir;

use super::*;
use crate::error::ErrorCode;
use crate::types::{GameSpec, InstanceConfig, LoaderKind};

struct Fixture {
    _temp: TempDir,
    paths: FsPaths,
    root: PathBuf,
    db: Arc<AppDb>,
    trash: TrashStore,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let paths = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
        paths.ensure_app_dirs().unwrap();
        paths.ensure_data_dirs().unwrap();
        let db = Arc::new(AppDb::open(paths.db_path()).unwrap());
        let trash = TrashStore::new(paths.clone(), db.clone());
        let root = paths.instances_dir().join("lane-s2");
        fs::create_dir_all(root.join("mods")).unwrap();
        fs::create_dir(root.join("config")).unwrap();
        let config = InstanceConfig::new(
            "lane-s2",
            "Lane S2",
            "2026-11-25T00:00:00Z",
            GameSpec {
                mc_version: "1.21.1".to_owned(),
                loader: LoaderKind::Vanilla,
                loader_version: String::new(),
            },
        );
        fs::write(
            root.join("instance.toml"),
            toml::to_string(&config).unwrap(),
        )
        .unwrap();
        Self {
            _temp: temp,
            paths,
            root,
            db,
            trash,
        }
    }

    fn write(&self, rel: &str, bytes: &[u8]) {
        fs::write(self.root.join(rel), bytes).unwrap();
    }

    fn read(&self, rel: &str) -> Vec<u8> {
        fs::read(self.root.join(rel)).unwrap()
    }

    fn trash(&self, rel: &str, remote: bool) -> TrashEntryRecord {
        self.trash
            .move_to_trash(&self.root.join(rel), "lane-s2", rel, remote)
            .unwrap()
    }

    fn snapshot(&self, manager: &SnapshotManager) -> SnapshotManifest {
        manager
            .create_snapshot(&self.root, 0, "test", &BTreeMap::new())
            .unwrap()
    }
}

#[test]
fn dictionary_batches_trigram_escapes_and_trigger_updates() {
    let fixture = Fixture::new();
    let records: Vec<_> = (0..513)
        .map(|idx| ZhModRecord {
            modrinth_slug: Some(format!("mod-{idx}")),
            curseforge_id: Some(idx),
            mcmod_id: None,
            en_name: format!("Mod {idx}"),
            zh_name: match idx {
                0 => "机械动力",
                511 => "钠",
                512 => "连锁采集",
                _ => "普通模组",
            }
            .to_owned(),
            aliases: if idx == 0 {
                "create %_\\ gears".to_owned()
            } else {
                String::new()
            },
            updated_at: "2026-11-25".to_owned(),
        })
        .collect();
    let db = &fixture.db;
    assert_eq!(db.upsert_zh_mod_batch(&records).unwrap(), 513);
    assert_eq!(db.zh_mod_count().unwrap(), 513);
    for (query, expected) in [
        (" 机械动力 ", 0),
        ("械动力", 0),
        ("钠", 511),
        ("连锁", 512),
        ("%", 0),
        ("_", 0),
        ("\\", 0),
        ("%_", 0),
    ] {
        let hits = db.search_zh_mods(query, 10).unwrap();
        assert_eq!(hits.len(), 1, "{query}");
        assert_eq!(hits[0].curseforge_id, Some(expected));
        assert_eq!(hits[0].score < 0.0, query.trim().chars().count() >= 3);
    }
    assert!(db.search_zh_mods("   ", 10).unwrap().is_empty());
    assert!(db.search_zh_mods("机\"械动", 10).unwrap().is_empty());
    let mut updated = records[0].clone();
    updated.modrinth_slug = None;
    updated.zh_name = "齿轮机械".to_owned();
    db.upsert_zh_mod_batch(&[updated]).unwrap();
    assert_eq!(db.zh_mod_count().unwrap(), 513);
    assert!(db.search_zh_mods("械动力", 10).unwrap().is_empty());
    assert_eq!(db.search_zh_mods("齿轮机", 10).unwrap().len(), 1);
    assert_eq!(
        db.lookup_zh_mod_by_slug("mod-0").unwrap().unwrap().zh_name,
        "齿轮机械"
    );
}

#[test]
fn trash_restore_eviction_order_and_pending_protection() {
    let f = Fixture::new();
    for (rel, data) in [
        ("mods/a.jar", b"local"),
        ("mods/b.jar", b"miror"),
        ("mods/c.jar", b"guard"),
    ] {
        f.write(rel, data);
    }
    let local = f.trash("mods/a.jar", false);
    let remote = f.trash("mods/b.jar", true);
    let protected = f.trash("mods/c.jar", true);
    assert!(!f.root.join("mods/a.jar").exists());
    assert_eq!(
        f.db.find_trash_by_sha256(&local.sha256).unwrap().unwrap(),
        local
    );
    assert_eq!(f.db.list_trash_entries().unwrap().len(), 3);
    for _ in 0..2 {
        f.trash
            .restore_blob_to(&local.sha256, &f.root.join("mods/a.jar"))
            .unwrap();
        assert_eq!(f.read("mods/a.jar"), b"local");
    }
    write_pending_op(
        &f.root,
        &PendingOpJournal {
            pre_snapshot_id: "snap_protected".to_owned(),
            op_kind: "remove_mod".to_owned(),
            created_at: 0,
            items: vec![old_mod(&protected, None)],
        },
    )
    .unwrap();
    let report = f.trash.evict(10, i64::MAX, 0).unwrap();
    assert_eq!(report.evicted_entries, 1);
    assert_eq!(report.remaining_bytes, 10);
    assert!(!f.trash.has_valid_blob(&remote.sha256).unwrap());
    assert!(f.trash.has_valid_blob(&local.sha256).unwrap());
    let report = f.trash.evict(0, 0, i64::MAX).unwrap();
    assert_eq!(report.evicted_entries, 1);
    assert_eq!(report.remaining_bytes, 5);
    assert!(f.trash.has_valid_blob(&protected.sha256).unwrap());
    assert!(f
        .trash
        .collect_protected_trash_blobs()
        .unwrap()
        .contains(&protected.blob_filename));
}

#[tokio::test]
async fn rollback_offline_and_missing_mod_leaves_instance_untouched() {
    let f = Fixture::new();
    let manager = SnapshotManager::new();
    f.write("mods/local.jar", b"v1");
    f.write("config/create.toml", b"a = 1\n");
    let snap = f.snapshot(&manager);
    let old = f.trash("mods/local.jar", false);
    f.write("mods/local.jar", b"v2");
    f.write("mods/new.jar", b"new");
    f.write("config/create.toml", b"a = 2\n");
    f.write("config/added.txt", b"added");
    let preflight = manager
        .preflight_rollback(&f.root, &snap.snapshot_id, &f.trash)
        .unwrap();
    assert_eq!(preflight.restorable_from_trash, ["mods/local.jar"]);
    assert_eq!(preflight.config_files_count, 2);
    manager
        .rollback_snapshot(&f.root, "lane-s2", &snap.snapshot_id, &f.trash, false)
        .await
        .unwrap();
    assert_eq!(f.read("mods/local.jar"), b"v1");
    assert_eq!(f.read("config/create.toml"), b"a = 1\n");
    assert!(!f.root.join("mods/new.jar").exists());
    assert!(!f.root.join("config/added.txt").exists());
    assert!(!f.root.join(".dmc/pending_op.json").exists());
    let restored_cfg = f.read("instance.toml");
    let decoded: InstanceConfig =
        toml::from_str(std::str::from_utf8(&restored_cfg).unwrap()).unwrap();
    assert_eq!(decoded.mutation_rev, 1);
    assert_eq!(manager.list_snapshots(&f.root).unwrap().len(), 2);

    f.trash("mods/local.jar", false);
    f.trash.evict(0, 0, i64::MAX).unwrap();
    assert!(!f.trash.has_valid_blob(&old.sha256).unwrap());
    f.write("config/create.toml", b"a = 3\n");
    f.write("mods/untouched.jar", b"untouched");
    assert_eq!(
        manager
            .rollback_snapshot(&f.root, "lane-s2", &snap.snapshot_id, &f.trash, false)
            .await
            .unwrap_err()
            .code,
        ErrorCode::RollbackMissingFiles
    );
    assert_eq!(f.read("instance.toml"), restored_cfg);
    assert_eq!(f.read("config/create.toml"), b"a = 3\n");
    assert_eq!(f.read("mods/untouched.jar"), b"untouched");
    assert_eq!(manager.list_snapshots(&f.root).unwrap().len(), 2);
    assert!(!f.root.join(".dmc/pending_op.json").exists());
}

#[tokio::test]
async fn recovery_preflights_unknown_files_and_missing_backups_before_writing() {
    let f = Fixture::new();
    let manager = SnapshotManager::new();
    f.write("mods/old.jar", b"old");
    f.write("config/create.toml", b"old settings");
    let snap = f.snapshot(&manager);
    let old_mod_record = f.trash("mods/old.jar", false);
    f.write("mods/new.jar", b"new mod");
    f.write("config/create.toml", b"external editor");
    let journal = PendingOpJournal {
        pre_snapshot_id: snap.snapshot_id.clone(),
        op_kind: "update".to_owned(),
        created_at: 0,
        items: vec![
            old_mod(&old_mod_record, None),
            PendingOpItem {
                rel_path: "mods/new.jar".to_owned(),
                existed_before: false,
                old_backup_ref: None,
                old_sha256: None,
                expected_new_sha256: Some(snapshots_io::fingerprint(b"new mod")),
            },
            PendingOpItem {
                rel_path: "config/create.toml".to_owned(),
                existed_before: true,
                old_backup_ref: Some("configs.tar.zst::config/create.toml".to_owned()),
                old_sha256: Some(snapshots_io::fingerprint(b"old settings")),
                expected_new_sha256: Some(snapshots_io::fingerprint(b"new settings")),
            },
        ],
    };
    write_pending_op(&f.root, &journal).unwrap();
    let pending_bytes = f.read(".dmc/pending_op.json");
    assert_eq!(
        manager.recover_pending_op(&f.root, &f.trash).await.unwrap(),
        PendingOpRecoveryOutcome::NeedsUserConfirmation {
            snapshot_id: snap.snapshot_id.clone(),
            unknown_files: vec!["config/create.toml".to_owned()],
            missing_backups: vec![],
        }
    );
    assert_eq!(f.read(".dmc/pending_op.json"), pending_bytes);
    assert_eq!(f.read("mods/new.jar"), b"new mod");
    assert_eq!(f.read("config/create.toml"), b"external editor");
    assert!(!f.root.join("mods/old.jar").exists());

    let blob = f
        .paths
        .data_root
        .join("trash/blobs")
        .join(&old_mod_record.blob_filename);
    f.write("config/create.toml", b"new settings");
    fs::write(&blob, b"bad").unwrap();
    assert_eq!(
        manager.recover_pending_op(&f.root, &f.trash).await.unwrap(),
        PendingOpRecoveryOutcome::NeedsUserConfirmation {
            snapshot_id: snap.snapshot_id.clone(),
            unknown_files: vec![],
            missing_backups: vec!["mods/old.jar".to_owned()],
        }
    );
    assert_eq!(f.read("mods/new.jar"), b"new mod");
    assert_eq!(f.read("config/create.toml"), b"new settings");
    fs::write(blob, b"old").unwrap();
    assert_eq!(
        manager.recover_pending_op(&f.root, &f.trash).await.unwrap(),
        PendingOpRecoveryOutcome::Recovered {
            snapshot_id: snap.snapshot_id,
            restored_files: 2,
            removed_new_files: 1,
        }
    );
    assert_eq!(f.read("mods/old.jar"), b"old");
    assert_eq!(f.read("config/create.toml"), b"old settings");
    assert!(!f.root.join("mods/new.jar").exists());
    assert_eq!(
        manager.recover_pending_op(&f.root, &f.trash).await.unwrap(),
        PendingOpRecoveryOutcome::NoPendingOp
    );
}

fn old_mod(record: &TrashEntryRecord, expected: Option<String>) -> PendingOpItem {
    PendingOpItem {
        rel_path: record.original_rel_path.clone(),
        existed_before: true,
        old_backup_ref: Some(format!("trash/blobs/{}", record.blob_filename)),
        old_sha256: Some(record.sha256.clone()),
        expected_new_sha256: expected,
    }
}

#[test]
fn workspace_pagination_edit_search_and_protected_paths() {
    let f = Fixture::new();
    let store = WorkspaceStore::new(&f.root);
    let written = store
        .write_text("config/create.toml", "first\nCaseSensitive\nlast")
        .unwrap();
    assert_eq!(written.before_sha256, None);
    assert_eq!(
        store.read_text("config/create.toml", 1, 1, None).unwrap(),
        "CaseSensitive\n"
    );
    assert_eq!(
        store
            .read_text("config/create.toml", 0, 1, Some(4))
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
    let edited = store
        .edit_text("config/create.toml", "last", "done")
        .unwrap();
    assert_eq!(edited.before_sha256, Some(written.after_sha256));
    store.write_text(".dmc/PROJECT.md", "# 计划").unwrap();
    assert_eq!(
        store.read_text(".dmc/PROJECT.md", 0, 1, None).unwrap(),
        "# 计划"
    );
    assert_eq!(
        store.list_dir("config").unwrap()[0].rel_path,
        "config/create.toml"
    );
    let found = store
        .search_text("config", "CASESENSITIVE", true, 10, 10)
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].line_number, 2);
    assert!(store
        .search_text("config", "CASESENSITIVE", false, 10, 10)
        .unwrap()
        .is_empty());
    assert!(store
        .search_text("config", "CASESENSITIVE", true, 0, 10)
        .unwrap()
        .is_empty());
    for path in [
        "instance.toml",
        ".dmc/pending_op.json",
        ".dmc/snapshots/data",
        ".dmc/sessions/session.jsonl",
        "Saves/world1/level.dat",
        "SAVES/world1/level.dat",
        "../escape.txt",
    ] {
        assert_eq!(
            store.write_text(path, "x").unwrap_err().code,
            ErrorCode::SandboxViolation
        );
        assert_eq!(
            store.read_text(path, 0, 1, None).unwrap_err().code,
            ErrorCode::SandboxViolation
        );
        assert_eq!(
            store.delete_entry(path).unwrap_err().code,
            ErrorCode::SandboxViolation
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&f.paths.app_dir, f.root.join("config/outside")).unwrap();
        assert_eq!(
            store
                .write_text("config/outside/escape", "x")
                .unwrap_err()
                .code,
            ErrorCode::SandboxViolation
        );
    }
    store.delete_entry("config/create.toml").unwrap();
    assert!(!f.root.join("config/create.toml").exists());
}

#[test]
fn endpoint_round_trip_masking_pid_and_private_mode() {
    let f = Fixture::new();
    assert_eq!(read_api_endpoint(&f.paths.app_dir).unwrap(), None);
    let token = generate_api_token();
    assert_eq!(token.len(), 64);
    assert!(token
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_ne!(token, generate_api_token());
    let info = ApiEndpointInfo {
        port: 54321,
        token,
        pid: 48150,
        version: "0.1.0".to_owned(),
    };
    let debug = format!("{info:?}");
    assert!(!debug.contains(&info.token));
    assert!(debug.contains("<REDACTED:api_token>"));
    let path = write_api_endpoint(&f.paths.app_dir, &info).unwrap();
    assert_eq!(path, f.paths.app_dir.join("run/api.json"));
    assert_eq!(
        read_api_endpoint(&f.paths.app_dir).unwrap(),
        Some(info.clone())
    );
    remove_api_endpoint_if_pid(&f.paths.app_dir, info.pid + 1).unwrap();
    assert!(path.exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            read_api_endpoint(&f.paths.app_dir).unwrap_err().code,
            ErrorCode::CredentialsInsecurePermissions
        );
        let real = path.with_file_name("real-endpoint");
        fs::rename(&path, &real).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert_eq!(
            read_api_endpoint(&f.paths.app_dir).unwrap_err().code,
            ErrorCode::CredentialsInsecurePermissions
        );
        write_api_endpoint(&f.paths.app_dir, &info).unwrap();
    }
    remove_api_endpoint_if_pid(&f.paths.app_dir, info.pid).unwrap();
    assert_eq!(read_api_endpoint(&f.paths.app_dir).unwrap(), None);
}

#[tokio::test]
async fn pending_and_starting_runs_block_rollback() {
    let f = Fixture::new();
    let manager = SnapshotManager::new();
    let snap = f.snapshot(&manager);
    f.db.insert_run_starting("lane-s2-test-run", "lane-s2", None)
        .unwrap();
    assert_eq!(
        manager
            .rollback_snapshot(&f.root, "lane-s2", &snap.snapshot_id, &f.trash, false)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    assert_eq!(
        manager
            .recover_pending_op(&f.root, &f.trash)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    f.db.mark_run_exited("lane-s2-test-run").unwrap();
    f.write(".dmc/pending_op.json", b"malformed journal");
    assert_eq!(
        manager
            .rollback_snapshot(&f.root, "lane-s2", &snap.snapshot_id, &f.trash, false)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    assert_eq!(f.read(".dmc/pending_op.json"), b"malformed journal");
    assert_eq!(manager.list_snapshots(&f.root).unwrap().len(), 1);
}

#[test]
fn snapshot_bounds_configs_and_ignores_symlinks() {
    let f = Fixture::new();
    let manager = SnapshotManager::new();
    #[cfg(unix)]
    {
        let outside = f.paths.app_dir.join("outside.txt");
        fs::write(&outside, b"outside snapshot").unwrap();
        std::os::unix::fs::symlink(&outside, f.root.join("config/outside.txt")).unwrap();
        std::os::unix::fs::symlink(&outside, f.root.join("mods/outside.jar")).unwrap();
        let snap = f.snapshot(&manager);
        assert!(snap.mods.is_empty());
        assert_eq!(snap.configs.len(), 1);
    }
    f.write("config/file.txt", &vec![0; (4 * 1024 * 1024) + 1]);
    assert!(manager
        .create_snapshot(&f.root, 0, "test", &BTreeMap::new())
        .is_err());
    fs::remove_file(f.root.join("config/file.txt")).unwrap();
    for i in 0..4 {
        f.write(&format!("config/big-{i}.txt"), &vec![0; 4 * 1024 * 1024]);
    }
    assert!(manager
        .create_snapshot(&f.root, 0, "test", &BTreeMap::new())
        .is_err());
}

#[tokio::test]
async fn rollback_uses_remote_source_when_no_local_copy_exists() {
    let f = Fixture::new();
    let manager = SnapshotManager::new();
    let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
        Ok(listener) => Some(listener),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => None,
        Err(err) => panic!("loopback test listener: {err}"),
    };
    let port = listener
        .as_ref()
        .map_or(9, |l| l.local_addr().unwrap().port());
    let rel = "mods/remote.jar";
    f.write(rel, b"remote content");
    let hints = BTreeMap::from([(
        rel.to_owned(),
        Some(format!("http://127.0.0.1:{port}/mod.jar")),
    )]);
    let snap = manager
        .create_snapshot(&f.root, 0, "remote", &hints)
        .unwrap();
    fs::remove_file(f.root.join(rel)).unwrap();
    let plan = manager
        .preflight_rollback(&f.root, &snap.snapshot_id, &f.trash)
        .unwrap();
    assert_eq!(plan.downloadable_from_remote, [rel]);

    // Some verification sandboxes disallow loopback sockets.
    let Some(listener) = listener else { return };
    let router = axum::Router::new().route(
        "/mod.jar",
        axum::routing::get(|| async { "remote content" }),
    );
    let server = tokio::spawn(async { axum::serve(listener, router).await.unwrap() });
    manager
        .rollback_snapshot(&f.root, "lane-s2", &snap.snapshot_id, &f.trash, false)
        .await
        .unwrap();
    assert_eq!(f.read(rel), b"remote content");
    assert_eq!(
        fs::read_dir(f.root.join(".dmc/snapshots")).unwrap().count(),
        2
    );
    server.abort();
}

#[test]
fn workspace_write_and_edit_enforce_two_mib_text_limit() {
    let f = Fixture::new();
    let store = WorkspaceStore::new(&f.root);
    let oversized = "a".repeat(WORKSPACE_MAX_TEXT_BYTES as usize + 1);
    assert_eq!(
        store
            .write_text("config/oversized.toml", &oversized)
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
    assert!(!f.root.join("config/oversized.toml").exists());

    store.write_text("config/grow.toml", "seed").unwrap();
    assert_eq!(
        store
            .edit_text("config/grow.toml", "seed", &oversized)
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        store.read_text("config/grow.toml", 0, 10, None).unwrap(),
        "seed"
    );
}

#[test]
fn trash_pin_lease_and_malformed_pending_op_keep_eviction_safe() {
    let f = Fixture::new();
    f.write("mods/pinned.jar", b"pinned-bytes");
    f.write("mods/evictable.jar", b"evict-bytes");
    f.write("mods/salvaged.jar", b"salvaged-bytes");
    let pinned = f.trash("mods/pinned.jar", true);
    let evictable = f.trash("mods/evictable.jar", true);
    let salvaged = f.trash("mods/salvaged.jar", true);

    let lease = f.trash.pin_hashes([pinned.sha256.clone()]).unwrap();
    fs::create_dir_all(f.paths.instances_dir().join(".deleting-123")).unwrap();
    let broken_dir = f.paths.instances_dir().join("broken-inst").join(".dmc");
    fs::create_dir_all(&broken_dir).unwrap();
    fs::write(
        broken_dir.join("pending_op.json"),
        format!(
            "{{\"corrupt\": true, \"ref\": \"trash/blobs/{}\", ",
            salvaged.blob_filename
        ),
    )
    .unwrap();

    let report = f.trash.evict(0, 0, i64::MAX).unwrap();
    assert_eq!(report.evicted_entries, 1);
    assert!(!f.trash.has_valid_blob(&evictable.sha256).unwrap());
    assert!(f.trash.has_valid_blob(&pinned.sha256).unwrap());
    assert!(f.trash.has_valid_blob(&salvaged.sha256).unwrap());

    drop(lease);
    let report = f.trash.evict(0, 0, i64::MAX).unwrap();
    assert_eq!(report.evicted_entries, 1);
    assert!(!f.trash.has_valid_blob(&pinned.sha256).unwrap());
    assert!(f.trash.has_valid_blob(&salvaged.sha256).unwrap());
}

#[tokio::test]
async fn snapshot_rolls_back_kubejs_project_md_and_packs_completely() {
    let f = Fixture::new();
    let manager = SnapshotManager::new().with_db(Arc::clone(&f.db));
    let write_rel = |rel: &str, data: &[u8]| {
        let p = f.root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    };
    write_rel(
        "kubejs/server_scripts/recipes.js",
        b"onEvent('recipes', v1)",
    );
    write_rel(".dmc/PROJECT.md", b"# Modpack v1");
    write_rel("datapacks/custom/pack.mcmeta", b"{\"pack\":1}");
    write_rel("resourcepacks/ui.zip", b"rp-v1");
    write_rel("shaderpacks/shader.zip", b"sp-v1");

    let snap = f.snapshot(&manager);
    assert_eq!(snap.schema_version, 2);
    let targets = BTreeMap::from([
        (
            ".dmc/PROJECT.md".to_owned(),
            Some(snapshots_io::fingerprint(b"# Modpack v1")),
        ),
        (
            "kubejs/server_scripts/recipes.js".to_owned(),
            Some(snapshots_io::fingerprint(b"onEvent('recipes', v1)")),
        ),
    ]);
    assert!(manager
        .untouched_snapshot_matches(&f.root, "lane-s2", &snap.snapshot_id, &targets)
        .unwrap());

    f.trash("datapacks/custom/pack.mcmeta", false);
    f.trash("resourcepacks/ui.zip", false);
    f.trash("shaderpacks/shader.zip", false);
    write_rel("kubejs/server_scripts/recipes.js", b"broken v2");
    write_rel("kubejs/startup_scripts/bad.js", b"crash()");
    write_rel("shaderpacks/extra.zip", b"extra");
    fs::remove_file(f.root.join(".dmc/PROJECT.md")).unwrap();

    manager
        .rollback_snapshot(&f.root, "lane-s2", &snap.snapshot_id, &f.trash, false)
        .await
        .unwrap();
    assert_eq!(
        f.read("kubejs/server_scripts/recipes.js"),
        b"onEvent('recipes', v1)"
    );
    assert_eq!(f.read(".dmc/PROJECT.md"), b"# Modpack v1");
    assert_eq!(f.read("datapacks/custom/pack.mcmeta"), b"{\"pack\":1}");
    assert_eq!(f.read("resourcepacks/ui.zip"), b"rp-v1");
    assert_eq!(f.read("shaderpacks/shader.zip"), b"sp-v1");
    assert!(!f.root.join("kubejs/startup_scripts/bad.js").exists());
    assert!(!f.root.join("shaderpacks/extra.zip").exists());
}

#[tokio::test]
async fn legacy_v1_rollback_preserves_untracked_packs_and_scripts() {
    use serde_json::json;

    let f = Fixture::new();
    let manager = SnapshotManager::new();
    f.write("mods/base.jar", b"old mod");
    let old = f.trash("mods/base.jar", false);
    f.write("mods/base.jar", b"new mod");
    f.write("mods/added.jar", b"added mod");
    f.write("config/a.toml", b"edited");
    let id = "snap_pre_scope_expansion";
    let dir = f.root.join(".dmc/snapshots").join(id);
    fs::create_dir_all(&dir).unwrap();
    let config_bytes = f.read("instance.toml");
    let encoder =
        zstd::Encoder::new(fs::File::create(dir.join("configs.tar.zst")).unwrap(), 1).unwrap();
    let mut tar = tar::Builder::new(encoder);
    let mut configs = Vec::new();
    for (path, data) in [
        ("instance.toml", config_bytes.as_slice()),
        ("config/a.toml", b"original"),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o600);
        tar.append_data(&mut header, path, data).unwrap();
        configs.push(json!({
            "rel_path": path,
            "size_bytes": data.len(),
            "sha256": compute_toml_fingerprint(data),
        }));
    }
    tar.into_inner().unwrap().finish().unwrap();
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "snapshot_id": id,
            "created_at": 1,
            "base_rev": 0,
            "op_kind": "legacy",
            "mods": [{
                "rel_path": "mods/base.jar",
                "sha256": old.sha256,
                "size_bytes": 7,
                "has_remote_source": false,
                "remote_url": null,
            }],
            "configs": configs,
        }))
        .unwrap(),
    )
    .unwrap();
    let untracked = [
        "resourcepacks/rp.zip",
        "shaderpacks/sh.zip",
        "datapacks/dp.zip",
        "kubejs/init.js",
        ".dmc/PROJECT.md",
    ];
    for path in untracked {
        let file = f.root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, path).unwrap();
    }
    let targets = ["mods/base.jar", "mods/added.jar", "config/a.toml"]
        .into_iter()
        .map(|path| (path.to_owned(), None))
        .collect();
    assert!(manager
        .untouched_snapshot_matches(&f.root, "lane-s2", id, &targets)
        .unwrap());
    assert!(!manager
        .untouched_snapshot_matches(
            &f.root,
            "lane-s2",
            id,
            &BTreeMap::from([("resourcepacks/rp.zip".to_owned(), None)])
        )
        .unwrap());
    manager
        .rollback_snapshot(&f.root, "lane-s2", id, &f.trash, false)
        .await
        .unwrap();
    assert_eq!(f.read("mods/base.jar"), b"old mod");
    assert!(!f.root.join("mods/added.jar").exists());
    assert_eq!(f.read("config/a.toml"), b"original");
    for path in untracked {
        assert_eq!(f.read(path), path.as_bytes());
    }
}

#[tokio::test]
async fn snapshot_entry_fingerprints_cover_mod_packs_and_raw_configs() {
    let f = Fixture::new();
    f.write("mods/a.jar", b"mod");
    f.write("config/a.toml", b"config");
    fs::create_dir(f.root.join("resourcepacks")).unwrap();
    f.write("resourcepacks/a.zip", b"pack");
    let core = crate::AppCore::open(f.paths.clone()).unwrap();
    let snapshot = core.create_instance_snapshot("lane-s2").await.unwrap();
    for path in [
        "mods/a.jar",
        "resourcepacks/a.zip",
        "config/a.toml",
        "instance.toml",
    ] {
        assert_eq!(
            core.snapshot_entry_fingerprint("lane-s2", &snapshot.snapshot_id, path)
                .await
                .unwrap(),
            Some(compute_toml_fingerprint(&f.read(path))),
        );
    }
    assert_eq!(
        core.snapshot_entry_fingerprint("lane-s2", &snapshot.snapshot_id, "mods/missing.jar")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn delete_snapshot_removes_only_target_and_blocks_pending_op() {
    let f = Fixture::new();
    let core = crate::AppCore::open(f.paths.clone()).unwrap();
    let first = core.create_instance_snapshot("lane-s2").await.unwrap();
    let second = core.create_instance_snapshot("lane-s2").await.unwrap();

    core.delete_instance_snapshot("lane-s2", &first.snapshot_id)
        .await
        .unwrap();
    let remaining = core.list_instance_snapshots("lane-s2").await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].snapshot_id, second.snapshot_id);

    // Deleting an already-deleted snapshot returns NOT_FOUND; invalid IDs fail closed.
    let missing = core
        .delete_instance_snapshot("lane-s2", &first.snapshot_id)
        .await
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
    let invalid = core
        .delete_instance_snapshot("lane-s2", "../escape")
        .await
        .unwrap_err();
    assert_eq!(invalid.code, ErrorCode::InvalidParams);

    // An active pending_op.json must block snapshot deletion to protect crash recovery.
    write_pending_op(
        &f.root,
        &PendingOpJournal {
            pre_snapshot_id: second.snapshot_id.clone(),
            op_kind: "test".into(),
            created_at: 1,
            items: Vec::new(),
        },
    )
    .unwrap();
    let busy = core
        .delete_instance_snapshot("lane-s2", &second.snapshot_id)
        .await
        .unwrap_err();
    assert_eq!(busy.code, ErrorCode::InstanceBusy);
}

#[test]
fn changed_retirement_preserves_the_verified_blob_and_the_drifted_copy() {
    let f = Fixture::new();
    let rel = "mods/retire.jar";
    f.write(rel, b"original");
    let snap = f.snapshot(&SnapshotManager::default());
    let entry = &snap.mods[0];
    let source = dir_handle::BoundDir::open_trusted_root(&f.root)
        .unwrap()
        .target(std::path::Path::new(rel), false)
        .unwrap();
    let (mut file, _) = source.open().unwrap().unwrap();
    let backup = f.trash.backup("lane-s2", entry, &mut file).unwrap();
    drop(file);
    f.write(rel, b"changed");
    let err = f.trash.retire_file(&source, &backup).unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    let displaced = fs::read_dir(f.paths.data_root.join("trash/blobs"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".retire-")
        })
        .unwrap();
    assert_eq!(fs::read(displaced).unwrap(), b"changed");
    f.trash
        .restore_blob_to(&entry.sha256, &source.path())
        .unwrap();
    assert_eq!(f.read(rel), b"original");
}

#[tokio::test]
async fn rollback_recovers_renamed_mod_and_reports_only_skipped_paths() {
    let f = Fixture::new();
    let manager = SnapshotManager::new();
    f.write("mods/z.jar", b"local only");
    f.write("mods/gone.jar", b"unavailable");
    let snap = f.snapshot(&manager);
    fs::rename(f.root.join("mods/z.jar"), f.root.join("mods/a.jar")).unwrap();
    fs::remove_file(f.root.join("mods/gone.jar")).unwrap();
    let plan = manager
        .preflight_rollback(&f.root, &snap.snapshot_id, &f.trash)
        .unwrap();
    assert_eq!(plan.missing_local_files, ["mods/gone.jar"]);
    let skipped = manager
        .rollback_cancellable(
            &f.root,
            "lane-s2",
            &snap.snapshot_id,
            &f.trash,
            true,
            None,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(skipped, ["mods/gone.jar"]);
    assert_eq!(f.read("mods/z.jar"), b"local only");
    assert!(!f.root.join("mods/a.jar").exists());
    assert!(!f.root.join("mods/gone.jar").exists());
}

#[tokio::test]
async fn rollback_cancellation_interrupts_lock_wait_without_journal() {
    use std::time::Duration;
    let f = Fixture::new();
    let manager = SnapshotManager::new();
    let snap = f.snapshot(&manager);
    let _lock = InstanceLockManager.acquire("lane-s2").await.unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut rollback = Box::pin(manager.rollback_cancellable(
        &f.root,
        "lane-s2",
        &snap.snapshot_id,
        &f.trash,
        false,
        None,
        cancel.clone(),
    ));
    tokio::select! {
        biased;
        result = &mut rollback => panic!("rollback did not wait: {result:?}"),
        () = tokio::task::yield_now() => {}
    }
    cancel.cancel();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), rollback)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        ErrorCode::Cancelled
    );
    assert!(!f.root.join(".dmc/pending_op.json").exists());
}

#[tokio::test]
async fn metadata_snapshots_and_legacy_directories_restore_only_instance_toml() {
    let f = Fixture::new();
    let manager = SnapshotManager::new();
    let store = InstanceStore::new(f.paths.clone(), f.db.clone()).unwrap();
    let mut config = store.load_instance("lane-s2").unwrap();
    let old_name = config.name.clone();
    config.name = "Edited".into();
    store.save_instance_atomic(&mut config).await.unwrap();
    let history = manager.list_snapshots(&f.root).unwrap();
    assert_eq!(history.len(), 1);
    let id = &history[0].snapshot_id;
    let manifest = f.root.join(".dmc/snapshots").join(id).join("manifest.json");
    let full: SnapshotManifest = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(full.schema_version, 3);
    assert_eq!(full.snapshot_id, *id);
    f.write("mods/untracked.jar", b"keep");
    f.write("config/settings.txt", b"keep too");
    for legacy in [false, true] {
        if legacy {
            fs::write(
                &manifest,
                serde_json::to_vec(&serde_json::json!({
                    "op_kind":"save_instance_config", "base_rev":0,
                    "items":[{"rel_path":"instance.toml", "old_sha256":full.configs[0].sha256}]
                }))
                .unwrap(),
            )
            .unwrap();
        }
        manager
            .rollback_snapshot(&f.root, "lane-s2", id, &f.trash, false)
            .await
            .unwrap();
        assert_eq!(store.load_instance("lane-s2").unwrap().name, old_name);
        assert_eq!(f.read("mods/untracked.jar"), b"keep");
        assert_eq!(f.read("config/settings.txt"), b"keep too");
    }
    manager.delete_snapshot(&f.root, id).unwrap();
    assert!(!manifest.exists());
}

#[test]
fn trash_scope_survives_root_switch_and_adopts_only_present_legacy_blobs() {
    let f = Fixture::new();
    f.write("mods/local.jar", b"old");
    let old = f.trash("mods/local.jar", false);
    let conn = rusqlite::Connection::open(f.paths.db_path()).unwrap();
    conn.execute("UPDATE trash_entries SET data_root=''", [])
        .unwrap();
    let paths = FsPaths::from_roots(&f.paths.app_dir, f._temp.path().join("other"));
    let other = Arc::new(AppDb::open_for_paths(&paths).unwrap());
    let trash = TrashStore::new(paths.clone(), other.clone());
    assert!(other.list_trash_entries().unwrap().is_empty());
    assert_eq!(other.total_trash_bytes().unwrap(), 0);
    assert!(!trash.has_valid_blob(&old.sha256).unwrap());
    assert_eq!(trash.evict(0, 0, i64::MAX).unwrap().evicted_entries, 0);
    let duplicate = paths.data_root.join("same.jar");
    fs::write(&duplicate, b"old").unwrap();
    let other_entry = trash
        .move_to_trash(&duplicate, "other", "mods/same.jar", false)
        .unwrap();
    assert_eq!(old.sha256, other_entry.sha256);
    assert_ne!(old.blob_filename, other_entry.blob_filename);
    conn.execute("UPDATE trash_entries SET data_root=''", [])
        .unwrap();
    // Public standalone TrashStore creation must also adopt its own legacy records.
    let direct = TrashStore::new(
        paths.clone(),
        Arc::new(AppDb::open(paths.db_path()).unwrap()),
    );
    assert!(direct.has_valid_blob(&other_entry.sha256).unwrap());
    let other = AppDb::open_for_paths(&paths).unwrap();
    assert_eq!(
        other.list_trash_entries().unwrap().as_slice(),
        std::slice::from_ref(&other_entry)
    );
    let first = AppDb::open_for_paths(&f.paths).unwrap();
    assert_eq!(
        first.list_trash_entries().unwrap().as_slice(),
        std::slice::from_ref(&old)
    );
    assert_eq!(first.total_trash_bytes().unwrap(), 3);
    assert!(f.trash.has_valid_blob(&old.sha256).unwrap());
    assert_eq!(trash.evict(0, 0, i64::MAX).unwrap().evicted_entries, 1);
    assert!(!trash.has_valid_blob(&old.sha256).unwrap());
    assert!(f.trash.has_valid_blob(&old.sha256).unwrap());
    assert_eq!(first.list_trash_entries().unwrap(), [old]);
}

#[test]
fn rejects_a_retirement_on_a_different_bound_volume() {
    assert_eq!(
        trash::check_retirement_volume(100, 200).unwrap_err().code,
        ErrorCode::InvalidParams
    );
    assert!(trash::check_retirement_volume(100, 100).is_ok());
    #[cfg(unix)]
    {
        use std::path::Path;
        let f = Fixture::new();
        let local = dir_handle::BoundDir::open_trusted_root(&f.root)
            .unwrap()
            .target(Path::new("mods/local.jar"), false)
            .unwrap();
        f.trash.require_retirement_volume(&local).unwrap();
        // /dev is a separate filesystem on Linux and macOS. Opening a target only
        // binds its parent, so this check never creates or touches a device file.
        let other = dir_handle::BoundDir::open_trusted_root(Path::new("/dev"))
            .unwrap()
            .file(Path::new("unused-retirement-test"))
            .unwrap();
        if local.directory_identity_and_name().0 .0 != other.directory_identity_and_name().0 .0 {
            assert_eq!(
                f.trash.require_retirement_volume(&other).unwrap_err().code,
                ErrorCode::InvalidParams
            );
        }
    }
}

#[tokio::test]
async fn cancelling_a_stalled_remote_rollback_cleans_stage_and_keeps_revision() {
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;
    let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
        Ok(listener) => Some(listener),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => None,
        Err(e) => panic!("bind loopback: {e}"),
    };
    let f = Fixture::new();
    let manager = SnapshotManager::new();
    let cancel = CancellationToken::new();
    let rel = "mods/remote.jar";
    f.write(rel, b"remote content");
    let port = listener
        .as_ref()
        .map_or(9, |l| l.local_addr().unwrap().port());
    let hints = BTreeMap::from([(rel.into(), Some(format!("http://127.0.0.1:{port}/mod.jar")))]);
    let snap = manager
        .create_snapshot(&f.root, 0, "remote", &hints)
        .unwrap();
    fs::remove_file(f.root.join(rel)).unwrap();
    let original = f.read("instance.toml");
    let Some(listener) = listener else {
        // Sandboxes without listening sockets still exercise token propagation into
        // the actual downloader and removal of its temporary recovery directory.
        let plan = manager
            .preflight_rollback(&f.root, &snap.snapshot_id, &f.trash)
            .unwrap();
        cancel.cancel();
        let result =
            trash::DownloadStage::download_sources(None, None, &f.root, &snap, &plan, cancel).await;
        assert_eq!(result.err().unwrap().code, ErrorCode::Cancelled);
        assert_eq!(
            fs::read_dir(f.root.join(".dmc/snapshots")).unwrap().count(),
            1
        );
        return;
    };
    let observed = cancel.clone();
    let server = tokio::spawn(async move {
        let (_socket, _) = listener.accept().await.unwrap();
        observed.cancel();
        std::future::pending::<()>().await;
    });
    let rollback = manager.rollback_cancellable(
        &f.root,
        "lane-s2",
        &snap.snapshot_id,
        &f.trash,
        false,
        None,
        cancel,
    );
    let result = tokio::time::timeout(Duration::from_secs(15), rollback)
        .await
        .unwrap();
    assert_eq!(result.unwrap_err().code, ErrorCode::Cancelled);
    server.abort();
    assert_eq!(f.read("instance.toml"), original);
    assert!(!f.root.join(".dmc/pending_op.json").exists());
    assert_eq!(
        fs::read_dir(f.root.join(".dmc/snapshots")).unwrap().count(),
        1
    );
}
