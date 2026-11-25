//! 验证连续修订段与正式实例外部改动拦截。

use std::collections::BTreeMap;
use std::fs;

use dmc_core::storage::{compute_toml_fingerprint, FsPaths};
use dmc_core::{AppCore, ErrorCode};

use crate::undo::{
    can_undo_turn, execute_turn_undo, TurnUndoOutcome, TurnUndoTracker, EXTERNAL_WRITE_HINT,
};

const TARGET: &str = "config/test.toml";

fn stamp(data: &[u8]) -> Option<String> {
    Some(format!("sha256:{}", compute_toml_fingerprint(data)))
}

async fn fixture(id: &str) -> (tempfile::TempDir, AppCore) {
    let temp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        temp.path().join("app"),
        temp.path().join("data"),
    ))
    .unwrap();
    core.create_instance(&super::instance(id)).await.unwrap();
    let root = core.instance_dir(id).unwrap();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(root.join(TARGET), b"setting = 0").unwrap();
    (temp, core)
}

#[tokio::test]
async fn interleaved_player_write_permanently_breaks_undo_anchor() {
    let id = "undo-interleaved";
    let (_temp, core) = fixture(id).await;
    let mut tracker = TurnUndoTracker::new("turn");
    let snap = core.create_instance_snapshot(id).await.unwrap();
    core.workspace_write(id, TARGET, "setting = 1")
        .await
        .unwrap();
    tracker.record_ai_mutation(
        &snap.snapshot_id,
        id,
        0,
        1,
        BTreeMap::from([(TARGET.into(), stamp(b"setting = 1"))]),
    );
    core.workspace_write(id, "config/player.toml", "player_choice = true")
        .await
        .unwrap();
    core.workspace_write(id, TARGET, "setting = 3")
        .await
        .unwrap();
    let mut anchor = tracker
        .record_ai_mutation(
            "later",
            id,
            2,
            3,
            BTreeMap::from([(TARGET.into(), stamp(b"setting = 3"))]),
        )
        .clone();
    assert!(anchor.interrupted_by_external_write);
    assert!(!can_undo_turn(&anchor, 3, false, false));
    assert_eq!(
        execute_turn_undo(&core, &mut anchor).await.unwrap(),
        TurnUndoOutcome::InterruptedByExternalWrite {
            message: EXTERNAL_WRITE_HINT.into()
        }
    );
    let root = core.instance_dir(id).unwrap();
    assert_eq!(
        fs::read(root.join("config/player.toml")).unwrap(),
        b"player_choice = true"
    );
    assert_eq!(fs::read(root.join(TARGET)).unwrap(), b"setting = 3");
    assert_eq!(core.load_instance(id).unwrap().mutation_rev, 3);
}

#[tokio::test]
async fn external_editor_change_without_revision_disables_undo_without_writing() {
    let id = "undo-external";
    let (_temp, core) = fixture(id).await;
    let mut tracker = TurnUndoTracker::new("turn");
    let snap = core.create_instance_snapshot(id).await.unwrap();
    core.workspace_write(id, TARGET, "setting = 1")
        .await
        .unwrap();
    let mut anchor = tracker
        .record_ai_mutation(
            &snap.snapshot_id,
            id,
            0,
            1,
            BTreeMap::from([
                (TARGET.into(), stamp(b"setting = 1")),
                ("config/still-missing.toml".into(), None),
            ]),
        )
        .clone();
    assert!(can_undo_turn(&anchor, 1, false, false));
    let root = core.instance_dir(id).unwrap();
    let metadata = fs::read(root.join("instance.toml")).unwrap();
    fs::write(root.join(TARGET), b"setting = 2 # edited outside").unwrap();
    assert_eq!(core.load_instance(id).unwrap().mutation_rev, 1);
    assert_eq!(
        execute_turn_undo(&core, &mut anchor).await.unwrap(),
        TurnUndoOutcome::InterruptedByExternalWrite {
            message: EXTERNAL_WRITE_HINT.into()
        }
    );
    assert!(anchor.interrupted_by_external_write);
    assert_eq!(
        fs::read(root.join(TARGET)).unwrap(),
        b"setting = 2 # edited outside"
    );
    assert_eq!(fs::read(root.join("instance.toml")).unwrap(), metadata);
    assert!(!root.join(".dmc/pending_op.json").exists());
}

#[tokio::test]
async fn pending_operation_blocks_undo_before_any_mutation() {
    let id = "undo-pending";
    let (_temp, core) = fixture(id).await;
    let pending = core.instance_dir(id).unwrap().join(".dmc/pending_op.json");
    fs::write(&pending, b"pending").unwrap();
    let mut tracker = TurnUndoTracker::new("turn");
    let mut anchor = tracker
        .record_ai_mutation("before", id, 0, 1, BTreeMap::new())
        .clone();
    assert!(!can_undo_turn(&anchor, 1, false, true));
    assert_eq!(
        execute_turn_undo(&core, &mut anchor)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    assert!(!anchor.interrupted_by_external_write);
    assert_eq!(fs::read(&pending).unwrap(), b"pending");
}

#[test]
fn contiguous_writes_preserve_first_snapshot_and_merge_latest_fingerprints() {
    let mut tracker = TurnUndoTracker::new("turn");
    tracker.record_ai_mutation(
        "first",
        "inst-a",
        10,
        11,
        BTreeMap::from([
            (TARGET.into(), stamp(b"first")),
            ("config/deleted.toml".into(), None),
        ]),
    );
    let anchor = tracker.record_ai_mutation(
        "second",
        "inst-a",
        11,
        12,
        BTreeMap::from([
            (TARGET.into(), stamp(b"second")),
            ("config/added.toml".into(), stamp(b"added")),
        ]),
    );
    assert_eq!(
        (
            anchor.base_rev,
            anchor.last_rev,
            anchor.snapshot_id.as_str()
        ),
        (10, 12, "first")
    );
    assert_eq!(anchor.target_fingerprints[TARGET], stamp(b"second"));
    assert_eq!(anchor.target_fingerprints["config/deleted.toml"], None);
    assert_eq!(
        anchor.target_fingerprints["config/added.toml"],
        stamp(b"added")
    );
    assert!(can_undo_turn(anchor, 12, false, false));
    assert!(!can_undo_turn(anchor, 13, false, false));
    assert!(!can_undo_turn(anchor, 12, true, false));
}

#[tokio::test]
async fn externally_recreated_deleted_file_disables_undo() {
    let id = "undo-recreated";
    let (_temp, core) = fixture(id).await;
    let snap = core.create_instance_snapshot(id).await.unwrap();
    core.workspace_delete(id, TARGET).await.unwrap();
    let mut tracker = TurnUndoTracker::new("turn");
    let mut anchor = tracker
        .record_ai_mutation(
            &snap.snapshot_id,
            id,
            0,
            1,
            BTreeMap::from([(TARGET.into(), None)]),
        )
        .clone();
    let root = core.instance_dir(id).unwrap();
    fs::write(root.join(TARGET), b"recreated externally").unwrap();
    assert!(matches!(
        execute_turn_undo(&core, &mut anchor).await.unwrap(),
        TurnUndoOutcome::InterruptedByExternalWrite { .. }
    ));
    assert_eq!(
        fs::read(root.join(TARGET)).unwrap(),
        b"recreated externally"
    );
    assert_eq!(core.load_instance(id).unwrap().mutation_rev, 1);
}

#[tokio::test]
async fn undo_restores_first_snapshot_for_a_clean_contiguous_turn() {
    let id = "undo-clean";
    let (_temp, core) = fixture(id).await;
    let mut tracker = TurnUndoTracker::new("turn");
    let snapshot = core.create_instance_snapshot(id).await.unwrap();
    for rev in 1..=2 {
        let text = format!("setting = {rev}");
        core.workspace_write(id, TARGET, &text).await.unwrap();
        tracker.record_ai_mutation(
            &snapshot.snapshot_id,
            id,
            rev - 1,
            rev,
            BTreeMap::from([(TARGET.into(), stamp(text.as_bytes()))]),
        );
    }
    let mut anchor = tracker.turn_ref(id).unwrap().clone();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        execute_turn_undo(&core, &mut anchor),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, TurnUndoOutcome::RolledBack);
    assert_eq!(
        fs::read(core.instance_dir(id).unwrap().join(TARGET)).unwrap(),
        b"setting = 0"
    );
    assert_eq!(core.load_instance(id).unwrap().mutation_rev, 3);
}

#[tokio::test]
async fn second_guard_runs_with_write_lock_held_and_rejection_writes_nothing() {
    use dmc_core::storage::GuardedRollbackOutcome;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };
    use std::time::Duration;

    let id = "undo-guard-recheck";
    let (_temp, core) = fixture(id).await;
    let root = core.instance_dir(id).unwrap();
    let snapshot = core.create_instance_snapshot(id).await.unwrap();
    let before = fs::read(root.join("instance.toml")).unwrap();
    let counter = AtomicUsize::new(0);
    let (entered, wait_entered) = tokio::sync::oneshot::channel();
    let entered = Mutex::new(Some(entered));
    let (leave, wait_leave) = std::sync::mpsc::channel();
    let rollback =
        core.rollback_instance_snapshot_guarded(id, &snapshot.snapshot_id, false, move |_| {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                return Ok(true);
            }
            entered.lock().unwrap().take().unwrap().send(()).unwrap();
            wait_leave.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(false)
        });
    let observe = async {
        tokio::time::timeout(Duration::from_secs(5), wait_entered)
            .await
            .unwrap()
            .unwrap();
        let locks = core.instance_locks();
        assert!(
            tokio::time::timeout(Duration::from_millis(25), locks.acquire(id))
                .await
                .is_err()
        );
        leave.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(rollback, observe);
    assert_eq!(result.unwrap(), GuardedRollbackOutcome::GuardRejected);
    assert_eq!(fs::read(root.join("instance.toml")).unwrap(), before);
    assert_eq!(fs::read(root.join(TARGET)).unwrap(), b"setting = 0");
    assert_eq!(core.list_instance_snapshots(id).await.unwrap().len(), 1);
    assert!(!root.join(".dmc/pending_op.json").exists());
}

#[tokio::test]
async fn formal_mod_install_records_before_fingerprint_and_detects_mid_turn_manual_jar_replace() {
    use crate::scheduler::ToolBatchScheduler;
    use crate::tools::FrozenTools;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    let id = "undo-mod-install-before";
    let (temp, core) = fixture(id).await;
    let core = Arc::new(core);
    let sched = ToolBatchScheduler::new(Arc::clone(&core), FrozenTools::build_default());
    let mut tracker = TurnUndoTracker::new("turn_mod");
    let cancel = CancellationToken::new();

    let v1_bytes = b"mod-jar-v1";
    let v1_sha = compute_toml_fingerprint(v1_bytes);
    let v1_temp = temp.path().join("v1.jar");
    fs::write(&v1_temp, v1_bytes).unwrap();
    let (_, fp1) = core.load_instance_with_fingerprint(id).unwrap();
    let first = sched
        .commit_verified_formal_mod(
            id,
            &fp1,
            "demo.jar",
            &v1_temp,
            &v1_sha,
            "https://cdn.modrinth.com/data/demo-1.jar",
            &cancel,
        )
        .await
        .unwrap();
    first.mutation.unwrap().record(&core, &mut tracker).await;
    assert!(!tracker.turn_ref(id).unwrap().interrupted_by_external_write);

    // Player manually replaces mods/demo.jar in Finder/Explorer without bumping mutation_rev.
    let root = core.instance_dir(id).unwrap();
    fs::write(root.join("mods/demo.jar"), b"player-manual-jar").unwrap();

    let v2_bytes = b"mod-jar-v2";
    let v2_sha = compute_toml_fingerprint(v2_bytes);
    let v2_temp = temp.path().join("v2.jar");
    fs::write(&v2_temp, v2_bytes).unwrap();
    let (_, fp2) = core.load_instance_with_fingerprint(id).unwrap();
    let second = sched
        .commit_verified_formal_mod(
            id,
            &fp2,
            "demo.jar",
            &v2_temp,
            &v2_sha,
            "https://cdn.modrinth.com/data/demo-2.jar",
            &cancel,
        )
        .await
        .unwrap();
    second.mutation.unwrap().record(&core, &mut tracker).await;
    let mut anchor = tracker.turn_ref(id).unwrap().clone();
    assert!(anchor.interrupted_by_external_write);
    assert_eq!(
        execute_turn_undo(&core, &mut anchor).await.unwrap(),
        TurnUndoOutcome::InterruptedByExternalWrite {
            message: EXTERNAL_WRITE_HINT.into()
        }
    );
}

#[tokio::test]
async fn first_touch_rejects_both_modified_and_new_external_files() {
    use std::sync::Arc;

    use crate::diary::SessionScope;
    use crate::llm_sse::StreamToolCall;
    use crate::scheduler::{ToolBatch, ToolBatchScheduler};
    use crate::tools::{encode_tool_name, FrozenTools};
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    for (id, touched, existed) in [
        ("undo_first_touch_b", "config/b.toml", true),
        ("undo_first_touch_c", "config/c.toml", false),
    ] {
        let (_temp, core) = fixture(id).await;
        let core = Arc::new(core);
        let root = core.instance_dir(id).unwrap();
        if existed {
            fs::write(root.join(touched), "initial").unwrap();
        }
        let workbench = crate::AiWorkbench::new(Arc::clone(&core));
        let mut session = workbench
            .open_or_create_session(&SessionScope::Global, id)
            .unwrap();
        let scheduler = ToolBatchScheduler::new(Arc::clone(&core), FrozenTools::build_default());
        let mut tracker = TurnUndoTracker::new("same_turn");
        for (index, (path, before, after)) in [
            (TARGET, "setting = 0", "setting = 1"),
            (touched, "external", "ai final"),
        ]
        .into_iter()
        .enumerate()
        {
            if index == 1 {
                fs::write(root.join(touched), "external").unwrap();
            }
            let calls = [StreamToolCall {
                id: format!("call_{index}"),
                index: 0,
                name: encode_tool_name("workspace.edit"),
                arguments: json!({"instance_id": id, "rel_path": path, "old": before, "new": after}),
            }];
            let result = scheduler
                .run_batch(
                    ToolBatch {
                        session_id: id,
                        turn_id: "same_turn",
                        calls: &calls,
                    },
                    &mut session.diary,
                    &mut tracker,
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            assert!(result.stopped.is_none());
            assert_eq!(fs::read_to_string(root.join(path)).unwrap(), after);
            assert_eq!(
                tracker.turn_ref(id).unwrap().interrupted_by_external_write,
                index == 1
            );
        }
        let mut anchor = tracker.turn_ref(id).unwrap().clone();
        assert!(matches!(
            workbench.undo_turn(&mut anchor).await.unwrap(),
            TurnUndoOutcome::InterruptedByExternalWrite { .. }
        ));
        assert_eq!(fs::read_to_string(root.join(touched)).unwrap(), "ai final");
    }
}
