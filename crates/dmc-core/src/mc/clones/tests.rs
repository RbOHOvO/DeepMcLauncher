//! 验证副本的物理隔离、三方应用恢复依据和命令定向。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::storage::{sha256_file_sync, FsPaths};
use crate::{AppCore, CallRequest, CommandDispatcher, DispatchChannel, ErrorCode};

struct Fixture {
    _tmp: TempDir,
    dispatcher: CommandDispatcher,
    data: PathBuf,
    formal: PathBuf,
}

impl Fixture {
    async fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let core = AppCore::open(FsPaths::from_roots(tmp.path().join("app"), &data)).unwrap();
        let dispatcher = CommandDispatcher::new(core, DispatchChannel::OfflineCli);
        let formal = data.join("instances/source");
        let fixture = Self {
            _tmp: tmp,
            dispatcher,
            data,
            formal,
        };
        fixture
            .call(
                "instance.create",
                json!({
                    "id": "source", "name": "测试", "mc_version": "1.21.1"
                }),
            )
            .await
            .unwrap();
        fixture
    }

    fn core(&self) -> &AppCore {
        self.dispatcher.core()
    }

    async fn call(&self, command: &str, params: Value) -> DmcResult<Value> {
        self.dispatcher
            .dispatch(
                CallRequest {
                    command: command.into(),
                    params,
                    confirm_token: None,
                },
                CancellationToken::new(),
            )
            .await
    }

    async fn clone(&self) -> (CloneMeta, PathBuf) {
        let meta = self.core().create_instance_clone("source").await.unwrap();
        let root = self.data.join("clones").join(&meta.clone_id);
        (meta, root)
    }

    fn finished_trial(&self, id: &str, run: &str) {
        let db = self.core().db().unwrap();
        db.insert_run_starting(run, "source", Some(id)).unwrap();
        db.record_run_starting_pid(run, 4242).unwrap();
        db.mark_run_exited(run).unwrap();
    }
}

fn write(root: &Path, relative: &str, data: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn read(root: &Path, relative: &str) -> String {
    fs::read_to_string(root.join(relative)).unwrap()
}

fn request(meta: &CloneMeta) -> CloneApplyRequest {
    CloneApplyRequest {
        clone_id: meta.clone_id.clone(),
        selected_paths: None,
        force_overwrite_conflicts: false,
    }
}

#[tokio::test]
async fn whitelist_quota_and_hooks_are_enforced_before_publication() {
    let f = Fixture::new().await;
    let original = read(&f.formal, INSTANCE)
        .replace("pre_launch = \"\"", "pre_launch = \"echo host-pre\"")
        .replace("post_exit = \"\"", "post_exit = \"echo host-post\"");
    write(&f.formal, INSTANCE, &original);
    let kept = [
        "mods/x.jar",
        "config/x.toml",
        "defaultconfigs/x",
        "kubejs/x.js",
        "datapacks/x",
        "resourcepacks/x",
        "shaderpacks/x",
        "options.txt",
        ".dmc/PROJECT.md",
    ];
    let excluded = [
        "SAVES/world/a",
        "logs/latest.log",
        "crash-reports/c",
        ".dmc/sessions/s",
        ".dmc/snapshots/s",
        ".dmc/save_repos/s",
        ".dmc/game_logs/r",
        "config/Saves/world",
    ];
    for rel in kept.into_iter().chain(excluded) {
        write(&f.formal, rel, "source");
    }
    let err = create_with_quota(&f.data, "source", Some(0)).unwrap_err();
    assert_eq!(err.code, ErrorCode::DiskFull);
    assert_eq!(fs::read_dir(f.data.join("clones")).unwrap().count(), 0);

    let (meta, clone) = f.clone().await;
    assert_eq!(meta.baseline_fingerprints.len(), kept.len() + 1);
    for rel in kept {
        assert_eq!(read(&clone, rel), "source");
        assert_eq!(
            meta.baseline_fingerprints[rel],
            sha256_file_sync(&f.formal.join(rel)).unwrap()
        );
    }
    for rel in excluded {
        assert!(!clone.join(rel).exists(), "{rel}");
    }
    let config = read(&clone, INSTANCE);
    assert!(config.contains("pre_launch = \"\"") && config.contains("post_exit = \"\""));
    assert!(original.contains("echo host-post") && original.contains("echo host-pre"));
    assert_eq!(read(&f.formal, INSTANCE), original);
    assert_eq!(
        meta.baseline_fingerprints[INSTANCE],
        sha256_file_sync(&f.formal.join(INSTANCE)).unwrap()
    );
    write(&clone, "mods/x.jar", "altered");
    assert_eq!(read(&f.formal, "mods/x.jar"), "source");
    assert_eq!(
        f.core()
            .diff_instance_clone(&meta.clone_id)
            .await
            .unwrap()
            .entries
            .len(),
        1
    );
}

#[tokio::test]
async fn diff_detects_conflict_and_force_preserves_recovery_data() {
    let f = Fixture::new().await;
    write(&f.formal, "mods/delete.jar", "old-mod");
    write(&f.formal, "mods/replace.jar", "old-mod2");
    write(&f.formal, "config/sample", "base");
    write(&f.formal, "saves/world/save", "player");
    let original =
        read(&f.formal, INSTANCE).replace("pre_launch = \"\"", "pre_launch = \"echo formal-hook\"");
    write(&f.formal, INSTANCE, &original);
    let (meta, clone) = f.clone().await;
    write(&clone, "config/sample", "tested");
    write(&clone, "mods/replace.jar", "new-mod2");
    write(&clone, "config/added", "new");
    write(&clone, "logs/latest.log", "ignored");
    write(&clone, "crash-reports/test", "ignored");
    write(&clone, ".dmc/game_logs/run.log", "ignored");
    fs::remove_file(clone.join("mods/delete.jar")).unwrap();
    write(&f.formal, "config/sample", "hand-edit");
    let report = f.core().diff_instance_clone(&meta.clone_id).await.unwrap();
    assert!(report.has_conflicts);
    assert_eq!(report.entries.len(), 4);
    assert!(report
        .entries
        .iter()
        .any(|entry| entry.rel_path == "config/sample" && entry.conflicts_with_formal));
    let mut req = request(&meta);
    assert_eq!(
        f.core()
            .apply_instance_clone(req.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::CloneBaseConflict
    );
    assert!(clone.exists());
    assert_eq!(read(&f.formal, "config/sample"), "hand-edit");
    assert_eq!(read(&f.formal, INSTANCE), original);
    assert!(f
        .core()
        .list_instance_snapshots("source")
        .await
        .unwrap()
        .is_empty());

    req.force_overwrite_conflicts = true;
    let outcome = f.core().apply_instance_clone(req).await.unwrap();
    assert_eq!(outcome.after_rev, outcome.before_rev + 1);
    assert_eq!(outcome.applied_paths.len(), 4);
    assert_eq!(outcome.target_fingerprints["mods/delete.jar"], None);
    assert_eq!(
        outcome.target_fingerprints["mods/replace.jar"].as_deref(),
        Some(
            sha256_file_sync(&f.formal.join("mods/replace.jar"))
                .unwrap()
                .as_str()
        )
    );
    assert_eq!(read(&f.formal, "config/sample"), "tested");
    assert_eq!(read(&f.formal, "saves/world/save"), "player");
    assert!(read(&f.formal, INSTANCE).contains("echo formal-hook"));
    assert!(!f.formal.join(".dmc/pending_op.json").exists());
    assert!(!clone.exists());
    let trash = f.core().db().unwrap().list_trash_entries().unwrap();
    assert_eq!(trash.len(), 2);
    let mut bytes = trash
        .iter()
        .map(|entry| read(&f.data, &format!("trash/blobs/{}", entry.blob_filename)))
        .collect::<Vec<_>>();
    bytes.sort_unstable();
    assert_eq!(bytes, ["old-mod", "old-mod2"]);
    f.core()
        .rollback_instance_snapshot("source", &outcome.snapshot_id, false)
        .await
        .unwrap();
    assert_eq!(read(&f.formal, "mods/delete.jar"), "old-mod");
    assert_eq!(read(&f.formal, "config/sample"), "hand-edit");
    assert!(!f.formal.join("config/added").exists());
}

#[tokio::test]
async fn trial_fingerprints_and_partial_selection_control_status() {
    let f = Fixture::new().await;
    let (meta, clone) = f.clone().await;
    let id = &meta.clone_id;
    write(&clone, "config/a", "a");
    write(&clone, "config/b", "b");
    let db = f.core().db().unwrap();
    db.insert_run_starting("foreign", "source", None).unwrap();
    db.mark_run_exited("foreign").unwrap();
    assert_eq!(
        f.core()
            .mark_clone_trial_verified(id, "foreign")
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
    f.finished_trial(id, "trial");
    let verified = f
        .core()
        .mark_clone_trial_verified(id, "trial")
        .await
        .unwrap();
    assert!(verified.trial_verified);
    assert_eq!(verified.last_trial_run_id.as_deref(), Some("trial"));
    write(&clone, "logs/latest.log", "does not invalidate the trial");
    let diff = f.core().diff_instance_clone(id).await.unwrap();
    assert_eq!(
        diff.verification_status,
        CloneVerificationStatus::VerifiedFull
    );
    let paths = ["config/a".to_owned()];
    let selected = evaluate_partial_selection(&diff, Some(&paths));
    assert_eq!(
        selected.verification_status,
        CloneVerificationStatus::UnverifiedPartialSelection
    );
    assert_eq!(
        selected.warning_zh.as_deref(),
        Some("当前部分选择未经试启动验证")
    );
    write(&clone, "config/b", "changed after trial");
    assert!(
        !f.core()
            .mark_clone_trial_verified(id, "trial")
            .await
            .unwrap()
            .trial_verified
    );
    assert_eq!(
        f.core()
            .diff_instance_clone(id)
            .await
            .unwrap()
            .verification_status,
        CloneVerificationStatus::NotTrialVerified
    );
    f.finished_trial(id, "trial2");
    f.core()
        .mark_clone_trial_verified(id, "trial2")
        .await
        .unwrap();

    let mut req = request(&meta);
    req.selected_paths = Some(paths.to_vec());
    let outcome = f.core().apply_instance_clone(req).await.unwrap();
    assert_eq!(
        outcome.verification_status,
        CloneVerificationStatus::UnverifiedPartialSelection
    );
    assert_eq!(outcome.applied_paths, paths);
    assert!(!f.formal.join("config/b").exists());
    assert!(!clone.exists());
}

#[tokio::test]
async fn active_runs_and_pending_operation_leave_clone_intact() {
    let f = Fixture::new().await;
    let db = f.core().db().unwrap();
    db.insert_run_starting("formal", "source", None).unwrap();
    let (meta, clone) = f.clone().await;
    assert_eq!(
        f.core()
            .apply_instance_clone(request(&meta))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    db.mark_run_exited("formal").unwrap();
    write(&f.formal, ".dmc/pending_op.json", "{}");
    assert_eq!(
        f.core()
            .apply_instance_clone(request(&meta))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    fs::remove_file(f.formal.join(".dmc/pending_op.json")).unwrap();
    db.insert_run_starting("clone", "source", Some(&meta.clone_id))
        .unwrap();
    assert_eq!(
        f.core()
            .discard_instance_clone(&meta.clone_id)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    assert!(clone.exists());
    db.mark_run_exited("clone").unwrap();
    let before = read(&f.formal, INSTANCE);
    f.core()
        .discard_instance_clone(&meta.clone_id)
        .await
        .unwrap();
    assert!(!clone.exists());
    assert_eq!(read(&f.formal, INSTANCE), before);
}

#[tokio::test]
async fn commands_target_clone_without_changing_formal_or_legacy_dispatch() {
    let f = Fixture::new().await;
    write(&f.formal, "config/setting", "formal");
    write(&f.formal, "mods/x.jar", "mod");
    let meta = f
        .call("instance.clone", json!({"instance_id":"source"}))
        .await
        .unwrap();
    let id = meta["clone_id"].as_str().unwrap();
    let workspace = |path| json!({"instance_id":"source", "clone_id":id, "path":path});
    let mut p = workspace("config/setting");
    p["text"] = json!("clone");
    f.call("workspace.write", p).await.unwrap();
    let mut edit = workspace("config/setting");
    edit["old"] = json!("clone");
    edit["new"] = json!("replacement");
    f.call("workspace.edit", edit).await.unwrap();
    assert_eq!(
        f.call("workspace.read", workspace("config/setting"))
            .await
            .unwrap(),
        "replacement"
    );
    assert_eq!(
        f.call(
            "workspace.read",
            json!({"instance_id":"source","clone_id":null,"path":"config/setting"})
        )
        .await
        .unwrap(),
        "formal"
    );
    assert_eq!(
        f.call("workspace.list", workspace("config")).await.unwrap()[0]["rel_path"],
        "config/setting"
    );
    let mut search = workspace("config");
    search["query"] = json!("replac");
    assert_eq!(
        f.call("workspace.search", search).await.unwrap()[0]["text"],
        "replacement"
    );

    let target = json!({"instance_id":"source", "clone_id":id});
    let mut toggle = target.clone();
    toggle["file_name"] = json!("x.jar");
    toggle["enable"] = json!(false);
    f.call("mod.toggle", toggle).await.unwrap();
    assert_eq!(
        f.call("mod.list", target.clone()).await.unwrap()[0]["enabled"],
        false
    );
    assert_eq!(
        f.call("mod.list", json!({"id":"source"})).await.unwrap()[0]["enabled"],
        true
    );
    f.call("jar.inspect", target.clone()).await.unwrap();
    f.call("crash.analyze", target).await.unwrap();
    f.call(
        "mod.remove",
        json!({"instance_id":"source","clone_id":id,"file_name":"x.jar.disabled"}),
    )
    .await
    .unwrap();
    f.call("workspace.delete", workspace("config/setting"))
        .await
        .unwrap();
    assert_eq!(
        f.call(
            "workspace.read",
            json!({"instance_id":"other","clone_id":id,"path":"config/setting"})
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::SandboxViolation
    );
    for path in [
        "instance.toml",
        "config/SAVES/a",
        "config/../options.txt",
        ".dmc/pending_op.json",
    ] {
        assert_eq!(
            f.call("workspace.read", workspace(path))
                .await
                .unwrap_err()
                .code,
            ErrorCode::SandboxViolation
        );
    }
    let mut unknown = workspace("config");
    unknown["unexpected"] = json!(1);
    assert_eq!(
        f.call("workspace.list", unknown).await.unwrap_err().code,
        ErrorCode::InvalidParams
    );
    let diff = f
        .call("instance.diff_clone", json!({"clone_id":id}))
        .await
        .unwrap();
    assert_eq!(diff["entries"].as_array().unwrap().len(), 2);
    assert_eq!(read(&f.formal, "config/setting"), "formal");
    assert!(f.formal.join("mods/x.jar").is_file());
    f.call("instance.discard_clone", json!({"clone_id":id}))
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn links_are_skipped_and_clone_roots_cannot_alias_formal_instances() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new().await;
    write(&f.formal, "saves/world/data", "secret");
    write(&f.formal, "config/legitimate", "content");
    symlink(f.formal.join("saves/world"), f.formal.join("config/follow")).unwrap();
    symlink(
        f.formal.join("saves/world/data"),
        f.formal.join("config/file"),
    )
    .unwrap();
    let (meta, clone) = f.clone().await;
    assert!(!clone.join("config/follow").exists());
    assert!(!clone.join("config/file").exists());
    f.core()
        .discard_instance_clone(&meta.clone_id)
        .await
        .unwrap();
    symlink(&f.formal, &clone).unwrap();
    assert_eq!(
        f.core()
            .discard_instance_clone(&meta.clone_id)
            .await
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    assert_eq!(read(&f.formal, "saves/world/data"), "secret");
}
