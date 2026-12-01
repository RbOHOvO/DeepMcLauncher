//! 验证副本的物理隔离、三方应用恢复依据和命令定向。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::storage::{sha256_file_sync, FsPaths};
use crate::RunState;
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
        let fingerprints = snapshot_clone_fingerprints(&self.data, id).unwrap();
        record_pending_trial(&self.data, "source", id, run, fingerprints).unwrap();
        self.exited_trial_record(id, run);
    }

    fn exited_trial_record(&self, id: &str, run: &str) {
        let db = self.core().db().unwrap();
        db.insert_run_starting(run, "source", Some(id)).unwrap();
        db.record_run_starting_pid(run, 4242).unwrap();
        db.mark_run_exited_with_outcome(run, Some(0), false)
            .unwrap();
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
        expected_entries: None,
        expected_trial_verified: None,
        expected_source_instance_id: None,
        expected_all_diff_paths: None,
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
    let err = create_with_quota(&f.data, "source", Some(0), &CancellationToken::new()).unwrap_err();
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

#[tokio::test]
async fn trial_verification_rejects_crash_stale_replay_and_post_launch_edits_and_accepts_stop() {
    let f = Fixture::new().await;
    let (meta, clone) = f.clone().await;
    let id = &meta.clone_id;
    let db = f.core().db().unwrap();
    write(&clone, "config/a.toml", "v1");

    // 1. 崩溃退出（exit_code = 1 且未受控停机）绝不能获 `VerifiedFull`。
    db.insert_run_starting("run_crash", "source", Some(id))
        .unwrap();
    db.record_run_starting_pid("run_crash", 4242).unwrap();
    db.mark_run_exited_with_outcome("run_crash", Some(1), false)
        .unwrap();
    assert_eq!(
        f.core()
            .mark_clone_trial_verified(id, "run_crash")
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );

    // 2. 主动停机（`stopped_by_user = true`，即便 Unix SIGTERM 退出码为 None）应验真通过。
    let fps = snapshot_clone_fingerprints(&f.data, id).unwrap();
    record_pending_trial(&f.data, "source", id, "run_stop", fps).unwrap();
    db.insert_run_starting("run_stop", "source", Some(id))
        .unwrap();
    db.record_run_starting_pid("run_stop", 4243).unwrap();
    db.mark_run_exited_with_outcome("run_stop", None, true)
        .unwrap();
    let verified = f
        .core()
        .mark_clone_trial_verified(id, "run_stop")
        .await
        .unwrap();
    assert!(verified.trial_verified);

    // 3. 试跑启动后改文件再调验真，不得将未测试修改盖章为 `VerifiedFull`。
    let fps2 = snapshot_clone_fingerprints(&f.data, id).unwrap();
    record_pending_trial(&f.data, "source", id, "run_tamper", fps2).unwrap();
    db.insert_run_starting("run_tamper", "source", Some(id))
        .unwrap();
    db.record_run_starting_pid("run_tamper", 4244).unwrap();
    db.mark_run_exited_with_outcome("run_tamper", Some(0), false)
        .unwrap();
    write(&clone, "config/a.toml", "mutated-after-launch");
    let after_tamper = f
        .core()
        .mark_clone_trial_verified(id, "run_tamper")
        .await
        .unwrap();
    assert!(!after_tamper.trial_verified);

    // 4. 禁止拿更早的历史运行 `run_stop` 重放盖章。
    assert_eq!(
        f.core()
            .mark_clone_trial_verified(id, "run_stop")
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
}

#[tokio::test]
async fn clone_reads_succeed_while_trial_running_and_default_java_avoids_zero() {
    let f = Fixture::new().await;
    write(&f.formal, "config/a.toml", "hello = 1");
    write(&f.formal, "mods/m.jar", "jar");
    let (meta, clone) = f.clone().await;
    let id = &meta.clone_id;

    let db = f.core().db().unwrap();
    db.insert_run_starting("live_trial", "source", Some(id))
        .unwrap();
    assert!(!f
        .core()
        .list_clone_mods("source", id)
        .await
        .unwrap()
        .is_empty());
    assert!(f
        .core()
        .inspect_target_mods("source", Some(id))
        .await
        .is_ok());
    assert!(f
        .core()
        .workspace_list_clone("source", id, "config")
        .await
        .is_ok());
    assert_eq!(
        f.core()
            .workspace_read_clone("source", id, "config/a.toml", 0, 10, None)
            .await
            .unwrap(),
        "hello = 1"
    );
    assert!(f
        .core()
        .workspace_search_clone("source", id, "config", "hello", false, 10, 10)
        .await
        .is_ok());
    assert!(f.core().diff_instance_clone(id).await.is_ok());
    assert_eq!(
        f.core()
            .workspace_write_clone("source", id, "config/a.toml", "blocked")
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    db.mark_run_exited("live_trial").unwrap();

    // 缺失 `<mc_version>.json` 时按 MC 版本号推导默认 Java 主版本，避免注入 `java@0`。
    let pool = crate::mc::SharedPool::from_data_root(&f.data);
    for (mc, expected) in [
        ("26.1", 25),
        ("1.21.1", 21),
        ("1.20.5", 21),
        ("1.18.2", 17),
        ("1.17.1", 16),
        ("1.12.2", 8),
    ] {
        let mut cfg = f.core().load_instance("source").unwrap();
        cfg.game.mc_version = mc.into();
        let req = inspect_request(&pool, &clone, cfg).unwrap();
        assert_eq!(req.java_major, expected, "mc={mc}");
    }
}

#[tokio::test]
async fn apply_clone_checks_selected_conflicts_only_rejects_empty_and_oversized_config() {
    let f = Fixture::new().await;
    write(&f.formal, "config/clean.toml", "v0");
    write(&f.formal, "config/conflict.toml", "v0");
    let (meta, clone) = f.clone().await;
    write(&clone, "config/clean.toml", "v1");
    write(&clone, "config/conflict.toml", "clone-edit");
    write(&f.formal, "config/conflict.toml", "formal-edit");

    // 1. 空选必须拒绝，且不递增 `mutation_rev` 也不销毁副本。
    let mut empty = request(&meta);
    empty.selected_paths = Some(vec![]);
    assert_eq!(
        f.core().apply_instance_clone(empty).await.unwrap_err().code,
        ErrorCode::InvalidParams
    );
    assert!(clone.exists());
    assert_eq!(f.core().load_instance("source").unwrap().mutation_rev, 0);

    // 2. 超过 4 MiB 的待合入配置文件必须被 `apply_clone` 拦截，避免写入后砖化正式快照。
    write(
        &clone,
        "config/huge.toml",
        &"x".repeat(4 * 1024 * 1024 + 16),
    );
    let mut huge_req = request(&meta);
    huge_req.selected_paths = Some(vec!["config/huge.toml".into()]);
    assert_eq!(
        f.core()
            .apply_instance_clone(huge_req)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
    fs::remove_file(clone.join("config/huge.toml")).unwrap();

    // 3. 仅勾选无冲突的 `config/clean.toml` 时，不得被未勾选的 `config/conflict.toml` 冲突阻断。
    let mut partial = request(&meta);
    partial.selected_paths = Some(vec!["config/clean.toml".into()]);
    partial.force_overwrite_conflicts = false;
    let outcome = f.core().apply_instance_clone(partial).await.unwrap();
    assert_eq!(outcome.applied_paths, ["config/clean.toml"]);
    assert_eq!(read(&f.formal, "config/clean.toml"), "v1");
    assert_eq!(read(&f.formal, "config/conflict.toml"), "formal-edit");
}

#[cfg(unix)]
#[tokio::test]
async fn real_clone_launch_auto_verifies_on_clean_exit_and_stop_but_not_on_crash() {
    use crate::mc::LaunchCommandSpec;
    use std::time::Duration;

    let f = Fixture::new().await;
    let (meta, clone) = f.clone().await;
    let id = &meta.clone_id;
    write(&clone, "config/trial.toml", "v1");

    // 1. 崩溃退出（exit 1）不应自动标记 `VerifiedFull`。
    let crash_spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), "exit 1".into()],
        working_dir: clone.clone(),
        env: BTreeMap::new(),
    };
    let crash_handle = f
        .core()
        .launch_custom_command_for_instance("source", Some(id), &crash_spec, vec![], false)
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if f.core()
            .db()
            .unwrap()
            .get_run(&crash_handle.run_id)
            .unwrap()
            .is_some_and(|r| r.state == RunState::Exited)
            && f.core().process_manager().active_run_ids().await.is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let after_crash = f.core().diff_instance_clone(id).await.unwrap();
    assert!(!after_crash.trial_verified);

    // 2. 受控停机（`stop_run`）返回后应已自动验真 `VerifiedFull`。
    let sleep_spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sleep"),
        args: vec!["15".into()],
        working_dir: clone.clone(),
        env: BTreeMap::new(),
    };
    let stop_handle = f
        .core()
        .launch_custom_command_for_instance("source", Some(id), &sleep_spec, vec![], false)
        .await
        .unwrap();
    f.core().stop_run(&stop_handle.run_id).await.unwrap();
    let after_stop = f.core().diff_instance_clone(id).await.unwrap();
    assert!(after_stop.trial_verified);
    assert_eq!(
        after_stop.verification_status,
        CloneVerificationStatus::VerifiedFull
    );
}

#[tokio::test]
async fn approved_clone_diff_rejects_rewritten_clone_bytes_and_changed_trial_status() {
    let f = Fixture::new().await;
    write(&f.formal, "config/base", "formal original");
    let (meta, clone) = f.clone().await;
    write(&clone, "config/base", "approved");
    let diff = f.core().diff_instance_clone(&meta.clone_id).await.unwrap();
    let mut req = request(&meta);
    req.expected_entries = Some(
        diff.entries
            .iter()
            .map(|entry| (entry.rel_path.clone(), ExpectedCloneApplyEntry::from(entry)))
            .collect(),
    );
    req.expected_trial_verified = Some(true);
    assert_eq!(
        f.core()
            .apply_instance_clone(req.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    req.expected_trial_verified = Some(diff.trial_verified);
    let mut missing = req.clone();
    missing.expected_entries = Some(Default::default());
    assert_eq!(
        f.core()
            .apply_instance_clone(missing)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    write(&f.formal, "config/base", "formal edited");
    req.force_overwrite_conflicts = true;
    assert_eq!(
        f.core()
            .apply_instance_clone(req.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert_eq!(read(&f.formal, "config/base"), "formal edited");
    write(&f.formal, "config/base", "formal original");
    write(&clone, "config/base", "rewritten after approval");
    assert_eq!(
        f.core().apply_instance_clone(req).await.unwrap_err().code,
        ErrorCode::Conflict
    );
    assert_eq!(read(&f.formal, "config/base"), "formal original");
    assert_eq!(f.core().load_instance("source").unwrap().mutation_rev, 0);
    assert!(!f.formal.join(".dmc/pending_op.json").exists());
}

#[tokio::test]
async fn trial_exit_requires_matching_persisted_launch_fingerprints() {
    let f = Fixture::new().await;
    let (meta, clone) = f.clone().await;
    let id = &meta.clone_id;
    write(&clone, "config/changed", "before exit");
    f.exited_trial_record(id, "unrecorded");
    assert!(f
        .core()
        .mark_clone_trial_verified(id, "unrecorded")
        .await
        .is_err());
    let (_, state) = load_state(&f.data, id).unwrap();
    assert!(!state.meta.trial_verified);
    assert!(state.verified_fingerprints.is_none());
    f.finished_trial(id, "recorded");
    assert!(
        f.core()
            .mark_clone_trial_verified(id, "recorded")
            .await
            .unwrap()
            .trial_verified
    );
}

#[tokio::test]
async fn full_post_merge_snapshot_budget_rejects_retained_plus_added_configs() {
    let f = Fixture::new().await;
    let (meta, clone) = f.clone().await;
    fs::create_dir_all(f.formal.join("config")).unwrap();
    // Four files keep each entry below the 4 MiB per-file cap while consuming 14 MiB total.
    for index in 0..4 {
        fs::File::create(f.formal.join(format!("config/retained-{index}")))
            .unwrap()
            .set_len(3_670_016)
            .unwrap();
    }
    fs::create_dir_all(clone.join("config")).unwrap();
    fs::File::create(clone.join("config/addition"))
        .unwrap()
        .set_len(3 * 1024 * 1024)
        .unwrap();
    let err = f
        .core()
        .apply_instance_clone(request(&meta))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    assert_eq!(fs::read_dir(f.formal.join("config")).unwrap().count(), 4);
    assert!(!f.formal.join("config/addition").exists());
    assert!(!f.formal.join(".dmc/pending_op.json").exists());
    assert_eq!(f.core().load_instance("source").unwrap().mutation_rev, 0);
}

#[tokio::test]
async fn failed_clone_spawn_clears_pending_trial_registration() {
    let f = Fixture::new().await;
    let (meta, clone) = f.clone().await;
    let spec = crate::mc::LaunchCommandSpec {
        program: clone.join("nonexistent-fixture-program"),
        working_dir: clone,
        args: vec![],
        env: Default::default(),
    };
    assert!(f
        .core()
        .launch_custom_command_for_instance("source", Some(&meta.clone_id), &spec, vec![], false,)
        .await
        .is_err());
    let (_, state) = load_state(&f.data, &meta.clone_id).unwrap();
    assert!(state.pending_trial_run_id.is_none());
    assert!(state.launch_fingerprints.is_none());
    assert!(!state.meta.trial_verified);
    let db = f.core().db().unwrap();
    let run_id = db.latest_clone_run_id(&meta.clone_id).unwrap().unwrap();
    assert_eq!(
        db.get_run(&run_id).unwrap().unwrap().state,
        RunState::Exited
    );
}

#[tokio::test]
async fn clone_apply_rejects_wrong_source_and_new_unapproved_diff_paths() {
    let fixture = Fixture::new().await;
    let (meta, clone) = fixture.clone().await;
    write(&clone, "config/approved.txt", "approved");
    let report = fixture
        .core()
        .diff_instance_clone(&meta.clone_id)
        .await
        .unwrap();
    let mut req = request(&meta);
    req.selected_paths = Some(vec!["config/approved.txt".into()]);
    req.expected_all_diff_paths = Some(report.entries.iter().map(|e| e.rel_path.clone()).collect());
    req.expected_source_instance_id = Some("wrong-source".into());
    assert_eq!(
        fixture
            .core()
            .apply_instance_clone(req.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict,
    );

    req.expected_source_instance_id = Some(report.source_instance_id);
    write(&clone, "config/unapproved.txt", "new unapproved file");
    assert_eq!(
        fixture
            .core()
            .apply_instance_clone(req)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict,
    );
    assert!(!fixture.formal.join("config/approved.txt").exists());
    assert_eq!(read(&clone, "config/unapproved.txt"), "new unapproved file");
}

thread_local! {
    static HASH_TRACE: std::cell::RefCell<Option<(PathBuf, Vec<String>)>> = const { std::cell::RefCell::new(None) };
}

/// 记录当前测试线程选中的正式文件哈希读取。
pub(super) fn trace_hash(root: &Path, rel: &str) {
    HASH_TRACE.with_borrow_mut(|trace| {
        if let Some((watched, paths)) = trace {
            if watched == root {
                paths.push(rel.to_owned());
            }
        }
    });
}

#[tokio::test]
async fn clone_diff_hashes_only_changed_formal_paths() {
    let f = Fixture::new().await;
    for i in 0..200 {
        write(&f.formal, &format!("mods/{i}.jar"), "base");
    }
    let (meta, clone) = f.clone().await;
    let diff = || {
        HASH_TRACE.with_borrow_mut(|trace| *trace = Some((f.formal.clone(), Vec::new())));
        let report = diff_clone(&f.data, &meta.clone_id).unwrap();
        let (_, paths) = HASH_TRACE.with_borrow_mut(Option::take).unwrap();
        (report, paths)
    };
    let (report, paths) = diff();
    assert!(report.entries.is_empty() && paths.is_empty());
    write(&clone, "mods/4.jar", "test");
    write(&f.formal, "mods/4.jar", "edit");
    let (report, paths) = diff();
    assert_eq!(paths, ["mods/4.jar"]);
    assert!(report.entries[0].conflicts_with_formal);

    fs::remove_file(clone.join("mods/4.jar")).unwrap();
    let (report, paths) = diff();
    assert_eq!(paths, ["mods/4.jar"]);
    assert_eq!(report.entries[0].kind, CloneDiffKind::Deleted);
    assert!(report.entries[0].conflicts_with_formal);
    #[cfg(unix)]
    {
        fs::remove_file(f.formal.join("mods/4.jar")).unwrap();
        std::os::unix::fs::symlink(f.formal.join("mods/5.jar"), f.formal.join("mods/4.jar"))
            .unwrap();
        let (report, paths) = diff();
        assert!(paths.is_empty());
        assert_eq!(report.entries[0].current_formal_sha256, None);
    }
}

#[tokio::test]
async fn buffered_clone_manifest_fallback_and_corruption() {
    let f = Fixture::new().await;
    let (_, clone) = f.clone().await;
    let config = f.core().load_instance("source").unwrap();
    let pool = SharedPool::from_data_root(&f.data);
    let path = pool.version_json_path(&config.game.mc_version).unwrap();
    assert_eq!(
        inspect_request(&pool, &clone, config.clone())
            .unwrap()
            .java_major,
        21
    );
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, br#"{"id":"1.21.1","mainClass":"Main","javaVersion":{"component":"test","majorVersion":25}}"#).unwrap();
    assert_eq!(
        inspect_request(&pool, &clone, config.clone())
            .unwrap()
            .java_major,
        25
    );
    fs::write(path, b"{").unwrap();
    assert_eq!(
        inspect_request(&pool, &clone, config).unwrap_err().code,
        ErrorCode::InvalidParams
    );
}

#[tokio::test]
async fn cancelled_clone_discards_staging_and_never_publishes() {
    let f = Fixture::new().await;
    let token = CancellationToken::new();
    token.cancel();
    let err = create_with_quota(&f.data, "source", None, &token).unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);
    assert_eq!(fs::read_dir(f.data.join("clones")).unwrap().count(), 0);
}

#[tokio::test]
async fn interrupted_discard_can_be_retried_and_swept_on_open() {
    let f = Fixture::new().await;
    let parent = f.data.join("clones");
    let (m, clone) = f.clone().await;
    fs::rename(&clone, parent.join(format!(".discarding-{}", m.clone_id))).unwrap();
    f.core().discard_instance_clone(&m.clone_id).await.unwrap();
    f.core().discard_instance_clone(&m.clone_id).await.unwrap();
    let (m, clone) = f.clone().await;
    let retired = parent.join(format!(".discarding-{}", m.clone_id));
    fs::rename(clone, &retired).unwrap();
    fs::create_dir(parent.join(".discarding-other")).unwrap();
    let (wrong, wrong_root) = f.clone().await;
    let wrong_name = parent.join(format!(".discarding-clone_{}", Ulid::new()));
    fs::rename(wrong_root, &wrong_name).unwrap();
    let unknown = parent.join(format!(".discarding-clone_{}", Ulid::new()));
    fs::create_dir(&unknown).unwrap();
    fs::write(unknown.join("unrelated"), b"preserve").unwrap();
    let paths = f.core().paths().unwrap().clone();
    drop(f.dispatcher);
    let _reopened = AppCore::open(paths).unwrap();
    assert!(!retired.exists());
    assert!(parent.join(".discarding-other").is_dir());
    assert!(unknown.join("unrelated").is_file());
    assert!(wrong_name.join(META).is_file());
    let state: CloneState =
        serde_json::from_slice(&fs::read(wrong_name.join(META)).unwrap()).unwrap();
    assert_eq!(state.meta.clone_id, wrong.clone_id);
}

#[test]
fn markerless_tombstone_rmdir_preserves_late_entry() {
    use crate::storage::dir_handle::BoundDir;
    let tmp = tempfile::tempdir().unwrap();
    let parent = BoundDir::open_trusted_root(tmp.path()).unwrap();
    let dir = parent.create_child("tombstone").unwrap();
    assert!(dir.sorted_entry_names().unwrap().is_empty());
    fs::write(dir.path().join("appeared"), b"keep").unwrap();
    assert!(parent.remove_empty_child("tombstone", dir).is_err());
    assert_eq!(
        fs::read(tmp.path().join("tombstone/appeared")).unwrap(),
        b"keep"
    );
}
