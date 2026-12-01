//! 离线发版反例、真实提交后取消、同目标屏障和五出口脱敏。

#[path = "common/approval_origin_tests.rs"]
mod approval_origin_tests;
mod common;
#[path = "common/redaction.rs"]
mod redaction;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use dmc_ai::cards::{AiCard, FeedbackChannel, FeedbackReply, FeedbackRequest};
use dmc_ai::diary::{DiaryEvent, FeedbackDecision, SessionScope, ToolResultStatus};
use dmc_ai::diary_resume::{read_session, ResumedSession};
use dmc_ai::llm_sse::StreamToolCall;
use dmc_ai::scheduler::{ToolBatch, ToolBatchOutcome, ToolBatchScheduler};
use dmc_ai::tools::FrozenTools;
use dmc_ai::undo::{TurnUndoOutcome, TurnUndoTracker, EXTERNAL_WRITE_HINT};
use dmc_ai::AiWorkbench;
use dmc_core::mc::clones::CloneVerificationStatus;
use dmc_core::{AppCore, DmcResult, ErrorCode};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use common::{call, Fixture};

const SETTINGS: &str = "config/settings.toml";
const INSTANCE: &str = "fixture-instance";

fn scheduler(core: &Arc<AppCore>) -> ToolBatchScheduler {
    ToolBatchScheduler::new(Arc::clone(core), FrozenTools::build_default())
}

fn session(core: &Arc<AppCore>, id: &str) -> ResumedSession {
    AiWorkbench::new(Arc::clone(core))
        .open_or_create_session(&SessionScope::Global, id)
        .unwrap()
}

async fn batch(
    scheduler: &ToolBatchScheduler,
    session: &mut ResumedSession,
    id: &str,
    turn: &str,
    calls: &[StreamToolCall],
    tracker: &mut TurnUndoTracker,
    cancel: CancellationToken,
) -> ToolBatchOutcome {
    scheduler
        .run_batch(
            ToolBatch {
                session_id: id,
                turn_id: turn,
                calls,
            },
            &mut session.diary,
            tracker,
            cancel,
        )
        .await
        .unwrap()
}

fn edit(old: &str, new: &str) -> StreamToolCall {
    call(
        0,
        "workspace.edit",
        json!({"instance_id": INSTANCE, "rel_path": SETTINGS, "old": old, "new": new}),
    )
}

fn tool(event: &DiaryEvent) -> (usize, ToolResultStatus, bool, &Value) {
    let DiaryEvent::ToolResult {
        call_index,
        status,
        synthetic,
        content,
        ..
    } = event
    else {
        panic!("预期工具结账");
    };
    (*call_index, *status, *synthetic, content)
}

fn read(root: &Path, relative: &str) -> String {
    fs::read_to_string(root.join(relative)).unwrap()
}

#[tokio::test]
async fn counterexample_1_interleaved_three_writes_disable_undo_and_preserve_manual_edit() {
    let f = Fixture::new();
    let root = f.instance(INSTANCE).await;
    let core = &f.core;
    let sched = scheduler(core);
    let mut session = session(core, "interleaved");
    let mut tracker = TurnUndoTracker::new("turn");
    let first = batch(
        &sched,
        &mut session,
        "interleaved",
        "turn",
        &[edit("0", "1")],
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(tool(&first.results[0]).1, ToolResultStatus::Ok);
    let mut second = edit("1", "3");
    second.id = "call_second".into();
    core.workspace_write(INSTANCE, "config/player.toml", "player = true")
        .await
        .unwrap();
    let later = batch(
        &sched,
        &mut session,
        "interleaved",
        "turn",
        &[second],
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(tool(&later.results[0]).1, ToolResultStatus::Ok);
    let mut anchor = tracker.turn_ref(INSTANCE).unwrap().clone();
    assert!(anchor.interrupted_by_external_write);
    assert_eq!(
        AiWorkbench::new(Arc::clone(core))
            .undo_turn(&mut anchor)
            .await
            .unwrap(),
        TurnUndoOutcome::InterruptedByExternalWrite {
            message: EXTERNAL_WRITE_HINT.into()
        }
    );
    assert_eq!(core.load_instance(INSTANCE).unwrap().mutation_rev, 3);
    assert_eq!(read(&root, "config/player.toml"), "player = true");
    assert_eq!(read(&root, SETTINGS), "value = 3");
}

#[tokio::test]
async fn counterexample_2_external_notepad_edit_fingerprint_blocks_undo_and_clean_undo_succeeds() {
    let f = Fixture::new();
    let root = f.instance(INSTANCE).await;
    let sched = scheduler(&f.core);
    let mut session = session(&f.core, "fingerprint");
    let wb = AiWorkbench::new(Arc::clone(&f.core));
    let mut tracker = TurnUndoTracker::new("first");
    let outcome = batch(
        &sched,
        &mut session,
        "fingerprint",
        "first",
        &[edit("0", "1")],
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(tool(&outcome.results[0]).1, ToolResultStatus::Ok);
    let mut anchor = tracker.turn_ref(INSTANCE).unwrap().clone();
    assert!(!anchor.interrupted_by_external_write);
    let metadata = read(&root, "instance.toml");
    fs::write(root.join(SETTINGS), "value = 2 # notepad").unwrap();
    assert!(matches!(
        wb.undo_turn(&mut anchor).await.unwrap(),
        TurnUndoOutcome::InterruptedByExternalWrite { .. }
    ));
    assert_eq!(read(&root, SETTINGS), "value = 2 # notepad");
    assert_eq!(read(&root, "instance.toml"), metadata);
    assert!(!root.join(".dmc/pending_op.json").exists());
    let mut tracker = TurnUndoTracker::new("second");
    for (n, (old, new)) in [("2", "3"), ("3", "4")].into_iter().enumerate() {
        let mut edit = edit(old, new);
        edit.id = format!("clean_{n}");
        let outcome = batch(
            &sched,
            &mut session,
            "fingerprint",
            "second",
            &[edit],
            &mut tracker,
            CancellationToken::new(),
        )
        .await;
        assert_eq!(tool(&outcome.results[0]).1, ToolResultStatus::Ok);
    }
    let mut anchor = tracker.turn_ref(INSTANCE).unwrap().clone();
    assert_eq!((anchor.base_rev, anchor.last_rev), (1, 3));
    assert_eq!(
        wb.undo_turn(&mut anchor).await.unwrap(),
        TurnUndoOutcome::RolledBack
    );
    assert_eq!(read(&root, SETTINGS), "value = 2 # notepad");
    assert_eq!(f.core.load_instance(INSTANCE).unwrap().mutation_rev, 4);
}

struct WaitForFeedback {
    root: PathBuf,
    reached: Arc<Notify>,
}

#[async_trait]
impl FeedbackChannel for WaitForFeedback {
    async fn request_feedback(
        &self,
        req: FeedbackRequest,
        cancel: CancellationToken,
    ) -> DmcResult<FeedbackReply> {
        let AiCard::CloneDiff(card) = req.card else {
            panic!("预期副本勾选卡")
        };
        assert_eq!(read(&self.root, SETTINGS), "value = 1");
        assert_eq!(
            card.selection.verification_status,
            CloneVerificationStatus::VerifiedFull
        );
        assert_eq!(
            card.evaluate_selection(Some(&[])).verification_status,
            CloneVerificationStatus::UnverifiedPartialSelection
        );
        assert_eq!(
            card.evaluate_selection(Some(&[])).warning_zh.as_deref(),
            Some("当前部分选择未经试启动验证")
        );
        self.reached.notify_one();
        cancel.cancelled().await;
        Ok(FeedbackReply::new(FeedbackDecision::Cancelled))
    }
}

#[tokio::test]
async fn counterexample_3_partial_commit_then_cancel_preserves_ok_and_closes_pending_cancelled() {
    let f = Fixture::new();
    let root = f.instance(INSTANCE).await;
    let mut session = session(&f.core, "cancel");
    let clone = common::owned_clone(&scheduler(&f.core), &mut session.diary, INSTANCE).await;
    f.core
        .workspace_write_clone(INSTANCE, &clone, "config/extra.toml", "extra = 1")
        .await
        .unwrap();
    common::verify_trial(
        &f,
        INSTANCE,
        &clone,
        "verified_trial",
        &["config/settings.toml", "config/extra.toml"],
    )
    .await;
    let reached = Arc::new(Notify::new());
    let sched = scheduler(&f.core).with_feedback_channel(Arc::new(WaitForFeedback {
        root: root.clone(),
        reached: Arc::clone(&reached),
    }));
    let mut tracker = TurnUndoTracker::new("turn");
    let cancel = CancellationToken::new();
    let calls = [
        edit("0", "1"),
        call(1, "instance.apply_clone", json!({"clone_id": clone})),
        call(
            2,
            "workspace.read",
            json!({"instance_id": INSTANCE, "rel_path": SETTINGS}),
        ),
    ];
    let outcome = batch(
        &sched,
        &mut session,
        "cancel",
        "turn",
        &calls,
        &mut tracker,
        cancel.clone(),
    );
    let cancel_when_waiting = async {
        tokio::time::timeout(Duration::from_secs(8), reached.notified())
            .await
            .unwrap();
        cancel.cancel();
    };
    let (outcome, ()) = tokio::join!(outcome, cancel_when_waiting);
    assert_eq!(outcome.stopped, Some(FeedbackDecision::Cancelled));
    assert_eq!(tool(&outcome.results[0]).1, ToolResultStatus::Ok);
    assert!(!tool(&outcome.results[0]).2);
    for event in &outcome.results[1..] {
        assert_eq!(
            (tool(event).1, tool(event).2),
            (ToolResultStatus::Cancelled, true)
        );
    }
    let events = read_session(session.diary.path()).unwrap();
    let cancelled = events
        .iter()
        .position(|event| {
            matches!(
                event,
                DiaryEvent::FeedbackResolved {
                    decision: FeedbackDecision::Cancelled,
                    ..
                }
            )
        })
        .unwrap();
    let first_result = events
        .iter()
        .position(
            |event| matches!(event, DiaryEvent::ToolResult { turn_id, .. } if turn_id == "turn"),
        )
        .unwrap();
    assert!(cancelled < first_result);
    assert!(events
        .iter()
        .any(|event| matches!(event, DiaryEvent::TurnSnapshotRef(anchor)
        if anchor.last_rev == 1 && !anchor.interrupted_by_external_write)));
    drop(session);
    let resumed = AiWorkbench::new(Arc::clone(&f.core))
        .resume_session(&SessionScope::Global, "cancel")
        .unwrap();
    assert_eq!(resumed.events, events);
    assert_eq!(read(&root, SETTINGS), "value = 1");
    assert!(!root.join("config/extra.toml").exists());
    assert!(f.core.diff_instance_clone(&clone).await.is_ok());
}

#[tokio::test]
async fn counterexample_4_active_and_starting_runs_block_ai_writes_and_undo() {
    let f = Fixture::new();
    let root = f.instance(INSTANCE).await;
    let sched = scheduler(&f.core);
    let mut s = session(&f.core, "busy");
    let mut tracker = TurnUndoTracker::new("before");
    let out = batch(
        &sched,
        &mut s,
        "busy",
        "before",
        &[edit("0", "1")],
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(tool(&out.results[0]).1, ToolResultStatus::Ok);
    let mut anchor = tracker.turn_ref(INSTANCE).unwrap().clone();
    let db = f.core.db().unwrap();
    db.insert_run_starting("running_jvm", INSTANCE, None)
        .unwrap();
    let pid = std::process::id();
    let start = dmc_core::mc::launcher::query_proc_start_time_ns(pid).unwrap();
    db.mark_run_running("running_jvm", pid, start).unwrap();
    db.insert_run_starting("starting_jvm", INSTANCE, None)
        .unwrap();
    drop(s);
    drop(sched);
    let Fixture { _temp: temp, core } = f;
    drop(core);
    let core = Arc::new(AppCore::open(Fixture::paths(&temp)).unwrap());
    let offline = dmc_core::commands::CommandDispatcher::new(
        (*core).clone(),
        dmc_core::commands::DispatchChannel::OfflineCli,
    );
    let wb = AiWorkbench::new(Arc::clone(&core));
    let mut s = session(&core, "busy");
    let sched = scheduler(&core);
    for run in ["running_jvm", "starting_jvm"] {
        let mut tracker = TurnUndoTracker::new(run);
        let out = batch(
            &sched,
            &mut s,
            "busy",
            run,
            &[edit("1", "2")],
            &mut tracker,
            CancellationToken::new(),
        )
        .await;
        assert_eq!(tool(&out.results[0]).3["error"]["code"], "INSTANCE_BUSY");
        assert_eq!(
            wb.undo_turn(&mut anchor).await.unwrap_err().code,
            ErrorCode::InstanceBusy
        );
        for (command, params) in [
            (
                "workspace.edit",
                json!({
                    "instance_id": INSTANCE, "rel_path": SETTINGS, "old": "1", "new": "2",
                }),
            ),
            (
                "snapshot.rollback",
                json!({
                    "instance_id": INSTANCE, "snapshot_id": anchor.snapshot_id,
                }),
            ),
        ] {
            let error = offline
                .dispatch(
                    dmc_core::CallRequest {
                        command: command.into(),
                        params,
                        confirm_token: None,
                    },
                    CancellationToken::new(),
                )
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::InstanceBusy);
        }
        assert_eq!(read(&root, SETTINGS), "value = 1");
        assert_eq!(core.load_instance(INSTANCE).unwrap().mutation_rev, 1);
        core.db().unwrap().mark_run_exited(run).unwrap();
    }
    assert_eq!(
        wb.undo_turn(&mut anchor).await.unwrap(),
        TurnUndoOutcome::RolledBack
    );
}

#[tokio::test]
async fn scheduler_parallel_reads_and_same_target_write_barrier_preserve_call_index_order() {
    let f = Fixture::new();
    let root = f.instance(INSTANCE).await;
    let clone = f.core.create_instance_clone(INSTANCE).await.unwrap();
    let gate = f
        .core
        .instance_locks()
        .acquire_for_clone(&clone.clone_id, f.core.db().unwrap())
        .await
        .unwrap();
    let mut signals = f.core.events().subscribe();
    let calls = [
        call(
            0,
            "instance.diff_clone",
            json!({"clone_id": clone.clone_id}),
        ),
        call(
            1,
            "workspace.read",
            json!({"instance_id": INSTANCE, "rel_path": SETTINGS}),
        ),
        call(
            2,
            "workspace.edit",
            json!({"instance_id": INSTANCE, "rel_path": SETTINGS, "old": "0", "new": "1"}),
        ),
        call(
            3,
            "workspace.read",
            json!({"instance_id": INSTANCE, "rel_path": SETTINGS}),
        ),
        call(4, "instance.list", json!({})),
    ];
    let mut session = session(&f.core, "barrier");
    let sched = scheduler(&f.core);
    let mut tracker = TurnUndoTracker::new("turn");
    let future = batch(
        &sched,
        &mut session,
        "barrier",
        "turn",
        &calls,
        &mut tracker,
        CancellationToken::new(),
    );
    let release = async {
        let received = tokio::time::timeout(Duration::from_secs(8), async {
            let mut received = Vec::new();
            while received.len() < 2 {
                let event = signals.recv().await.unwrap();
                if event.topic == "ai.tool_settled" {
                    received.push(event.payload["call_index"].as_u64().unwrap());
                }
            }
            received
        })
        .await
        .unwrap();
        assert!(
            received.contains(&1) && received.contains(&4),
            "{received:?}"
        );
        assert_eq!(read(&root, SETTINGS), "value = 0");
        drop(gate);
    };
    let (outcome, ()) = tokio::join!(future, release);
    for (index, event) in outcome.results.iter().enumerate() {
        assert_eq!(
            (tool(event).0, tool(event).1),
            (index, ToolResultStatus::Ok)
        );
    }
    assert_eq!(tool(&outcome.results[1]).3, "value = 0");
    assert_eq!(tool(&outcome.results[3]).3, "value = 1");
    let events = read_session(session.diary.path()).unwrap();
    let order: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            DiaryEvent::ToolResult { call_index, .. } => Some(*call_index),
            _ => None,
        })
        .collect();
    assert_eq!(order, [0, 1, 2, 3, 4]);
}

#[tokio::test]
async fn counterexample_6_five_exit_redaction_and_artifact_session_isolation() {
    redaction::verify().await;
}

#[tokio::test]
async fn clone_launch_l3_approval_exposes_redacted_custom_java_and_jvm_args() {
    use dmc_core::commands::{L3ApprovalHandler, L3ApprovalRequest, L3Decision};
    use dmc_core::{GameSpec, InstanceConfig, JavaMode, LoaderKind};
    use std::sync::Mutex;

    let f = Fixture::new();
    f.core.redactor().register("secret", "tok_jvm_secret_777");
    let mut cfg = InstanceConfig::new(
        INSTANCE,
        "测试版本",
        "2026-11-25T00:00:00Z",
        GameSpec {
            mc_version: "1.21.1".into(),
            loader: LoaderKind::Fabric,
            loader_version: "0.16.10+build.1".into(),
        },
    );
    cfg.runtime.java_mode = JavaMode::Custom;
    cfg.runtime.java_path = "/opt/custom-jdk-21/bin/java".into();
    cfg.runtime.extra_jvm_args = vec![
        "-javaagent:/opt/agent.jar=tok_jvm_secret_777".into(),
        "-Dcustom.flag=1".into(),
    ];
    f.core.create_instance(&cfg).await.unwrap();
    let mut s = session(&f.core, "l3_check");
    let clone = common::owned_clone(&scheduler(&f.core), &mut s.diary, INSTANCE).await;

    struct CaptureL3(Arc<Mutex<Option<L3ApprovalRequest>>>);
    #[async_trait]
    impl L3ApprovalHandler for CaptureL3 {
        async fn request_approval(&self, req: L3ApprovalRequest) -> DmcResult<L3Decision> {
            *self.0.lock().unwrap() = Some(req);
            Ok(L3Decision::Denied)
        }
    }

    let captured = Arc::new(Mutex::new(None));
    let sched =
        scheduler(&f.core).with_l3_approval_handler(Arc::new(CaptureL3(Arc::clone(&captured))));
    let mut tracker = TurnUndoTracker::new("turn_l3");
    let launch_out = batch(
        &sched,
        &mut s,
        "l3_check",
        "turn_l3",
        &[call(0, "mc.launch", json!({"clone_id": clone}))],
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(
        tool(&launch_out.results[0]).1,
        ToolResultStatus::ApprovalDenied
    );
    let l3_req = captured
        .lock()
        .unwrap()
        .clone()
        .expect("L3 approval invoked");
    assert_eq!(l3_req.channel, dmc_core::DispatchChannel::AiAgent);
    assert_eq!(l3_req.origin_session_id.as_deref(), Some("l3_check"));
    assert_eq!(l3_req.origin_turn_id.as_deref(), Some("turn_l3"));
    assert!(!l3_req.require_typed_confirmation);
    assert!(l3_req
        .target_summary
        .contains("/opt/custom-jdk-21/bin/java"));
    assert!(l3_req
        .target_summary
        .contains("-javaagent:/opt/agent.jar=<REDACTED:secret>"));
    assert!(!l3_req.target_summary.contains("tok_jvm_secret_777"));
}

struct EditCloneAfterApproval {
    core: Arc<AppCore>,
    clone: String,
    file: PathBuf,
}

#[async_trait]
impl FeedbackChannel for EditCloneAfterApproval {
    async fn request_feedback(
        &self,
        req: FeedbackRequest,
        _cancel: CancellationToken,
    ) -> DmcResult<FeedbackReply> {
        let AiCard::CloneDiff(card) = req.card else {
            panic!("应请求确认副本差异卡");
        };
        assert_eq!(card.selection.selected_paths, [SETTINGS]);
        // The card already contains the approved hash. The change occurs while
        // holding the same clone lock that the eventual apply must acquire.
        let _guard = self
            .core
            .instance_locks()
            .acquire_for_clone(&self.clone, self.core.db()?)
            .await?;
        fs::write(&self.file, "changed after approval")?;
        Ok(FeedbackReply::new(FeedbackDecision::Approved))
    }
}

#[tokio::test]
async fn clone_diff_approval_is_invalidated_if_a_selected_file_drifts() {
    assert_drift_after_full_selection(SETTINGS).await;
}

#[tokio::test]
async fn adding_an_unapproved_path_invalidates_full_clone_diff_and_preserves_clone() {
    assert_drift_after_full_selection("config/extra.toml").await;
}

async fn assert_drift_after_full_selection(edited: &str) {
    let f = Fixture::new();
    let root = f.instance(INSTANCE).await;
    let mut diary = session(&f.core, "diff_cas");
    let clone = common::owned_clone(&scheduler(&f.core), &mut diary.diary, INSTANCE).await;
    let paths = f.core.paths().unwrap();
    let clone_root = paths.data_root.join("clones").join(&clone);
    fs::write(clone_root.join(SETTINGS), "approved content").unwrap();
    let scheduler = scheduler(&f.core).with_feedback_channel(Arc::new(EditCloneAfterApproval {
        core: Arc::clone(&f.core),
        clone: clone.clone(),
        file: clone_root.join(edited),
    }));
    let mut tracker = TurnUndoTracker::new("turn");
    let calls = [call(0, "instance.apply_clone", json!({"clone_id": clone}))];
    let out = batch(
        &scheduler,
        &mut diary,
        "diff_cas",
        "turn",
        &calls,
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    let payload = tool(&out.results[0]).3;
    assert_eq!(payload["error"]["code"], "CONFLICT");
    assert!(payload["error"]["message"]
        .as_str()
        .unwrap()
        .contains("重新确认"));
    assert_eq!(read(&root, SETTINGS), "value = 0");
    assert_eq!(f.core.load_instance(INSTANCE).unwrap().mutation_rev, 0);
    assert_eq!(read(&clone_root, edited), "changed after approval");
    assert!(!root.join("config/extra.toml").exists());
}

struct EditLaunchConfigAfterApproval(PathBuf);

#[async_trait]
impl dmc_core::L3ApprovalHandler for EditLaunchConfigAfterApproval {
    async fn request_approval(
        &self,
        request: dmc_core::L3ApprovalRequest,
    ) -> DmcResult<dmc_core::L3Decision> {
        assert!(request.target_summary.contains("stub-java"));
        let config = fs::read_to_string(&self.0)?.replace("stub-java", "different-java");
        fs::write(&self.0, config)?;
        Ok(dmc_core::L3Decision::Approved)
    }
}

fn configure_clone_for_local_launch(core: &AppCore, clone: &str, vanilla: bool) -> PathBuf {
    let paths = core.paths().unwrap();
    let config_path = paths
        .data_root
        .join("clones")
        .join(clone)
        .join("instance.toml");
    let mut config = fs::read_to_string(&config_path)
        .unwrap()
        .replace("java_mode = \"auto\"", "java_mode = \"custom\"")
        .replace("java_path = \"\"", "java_path = \"stub-java\"");
    if vanilla {
        config = config.replace("loader = \"fabric\"", "loader = \"vanilla\"");
    }
    fs::write(&config_path, config).unwrap();
    let pool = dmc_core::mc::SharedPool::from_data_root(&paths.data_root);
    let meta = pool.version_json_path("1.21.1").unwrap();
    let jar = pool.client_jar_path("1.21.1").unwrap();
    fs::create_dir_all(meta.parent().unwrap()).unwrap();
    fs::create_dir_all(jar.parent().unwrap()).unwrap();
    fs::write(meta, br#"{"id":"1.21.1","mainClass":"Main"}"#).unwrap();
    fs::write(jar, b"placeholder client").unwrap();
    config_path
}

#[tokio::test]
async fn clone_launch_rejects_a_config_changed_after_l3_capture() {
    let f = Fixture::new();
    f.instance(INSTANCE).await;
    let mut diary = session(&f.core, "clone_launch_cas");
    let clone = common::owned_clone(&scheduler(&f.core), &mut diary.diary, INSTANCE).await;
    let config_path = configure_clone_for_local_launch(&f.core, &clone, true);
    let scheduler = scheduler(&f.core)
        .with_l3_approval_handler(Arc::new(EditLaunchConfigAfterApproval(config_path)));
    let mut tracker = TurnUndoTracker::new("turn");
    let calls = [call(0, "mc.launch", json!({"clone_id": clone}))];
    let out = batch(
        &scheduler,
        &mut diary,
        "clone_launch_cas",
        "turn",
        &calls,
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(
        tool(&out.results[0]).3["error"]["code"],
        "CLONE_BASE_CONFLICT"
    );
    assert!(f
        .core
        .db()
        .unwrap()
        .list_active_for_instance(INSTANCE)
        .unwrap()
        .is_empty());
}

struct ApproveLaunch;

#[async_trait]
impl dmc_core::L3ApprovalHandler for ApproveLaunch {
    async fn request_approval(
        &self,
        _: dmc_core::L3ApprovalRequest,
    ) -> DmcResult<dmc_core::L3Decision> {
        Ok(dmc_core::L3Decision::Approved)
    }
}

#[tokio::test]
async fn clone_loader_preparation_pauses_with_both_mirrors_disabled() {
    assert_clone_launch_pauses_for_mirrors(false).await;
}

#[tokio::test]
async fn quilt_clone_launch_skips_bmclapi_when_official_source_is_disabled() {
    assert_clone_launch_pauses_for_mirrors(true).await;
}

async fn assert_clone_launch_pauses_for_mirrors(quilt_with_bmclapi: bool) {
    let f = Fixture::new();
    f.instance(INSTANCE).await;
    let mut diary = session(&f.core, "clone_no_mirror");
    let clone = common::owned_clone(&scheduler(&f.core), &mut diary.diary, INSTANCE).await;
    let config_path = configure_clone_for_local_launch(&f.core, &clone, false);
    if quilt_with_bmclapi {
        let config = fs::read_to_string(&config_path)
            .unwrap()
            .replace("loader = \"fabric\"", "loader = \"quilt\"");
        fs::write(&config_path, config).unwrap();
    }
    f.core
        .set_mirror_enabled("bmclapi", quilt_with_bmclapi)
        .await
        .unwrap();
    f.core.set_mirror_enabled("mojang", false).await.unwrap();
    let scheduler = scheduler(&f.core).with_l3_approval_handler(Arc::new(ApproveLaunch));
    let mut tracker = TurnUndoTracker::new("turn");
    let calls = [call(0, "mc.launch", json!({"clone_id": clone}))];
    let out = batch(
        &scheduler,
        &mut diary,
        "clone_no_mirror",
        "turn",
        &calls,
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(tool(&out.results[0]).3["error"]["code"], "PAUSED_NO_MIRROR");
}
