//! Check crash recovery across provider ID collisions, mid-batch redaction updates and early commit.

use super::*;
use crate::diary::{SessionScope, ToolResultStatus};
use crate::diary_resume::resume_session;
use dmc_core::storage::FsPaths;
use serde_json::json;

#[tokio::test]
async fn opaque_ids_survive_redaction_collisions_and_recover_write_before_batch_closure() {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    let core = Arc::new(AppCore::open(paths.clone()).unwrap());
    let scheduler = ToolBatchScheduler::new(core.clone(), FrozenTools::build_default());
    let redactor = core.redactor();
    let mut diary =
        SessionDiary::create(&paths, "journal", SessionScope::Global, redactor).unwrap();
    let path = diary.path().to_owned();
    let calls: Vec<_> = ["fixture-secret-1", "fixture-secret-2"]
        .into_iter()
        .enumerate()
        .map(|(index, id)| {
            redactor.register("secret", id);
            StreamToolCall {
                index,
                id: id.into(),
                name: "memory__save".into(),
                arguments: json!({}),
            }
        })
        .collect();
    let ids = calls
        .iter()
        .map(|_| format!("dmcj_{}", ulid::Ulid::new()))
        .collect::<Vec<_>>();
    let turn = BatchContext {
        branch_clones: Default::default(),
        session: "journal",
        turn: "turn",
        diary: Mutex::new(&mut diary),
        cancel: CancellationToken::new(),
        stop: Mutex::new(None),
        mcp_revoked: AtomicBool::new(false),
        repair: None,
        mode: HarnessMode::Default,
    };
    scheduler.journal_calls(&turn, &calls, &ids).await.unwrap();
    redactor.register("late", &ids[1]);
    let result = DiaryEvent::ToolResult {
        turn_id: "turn".into(),
        call_id: ids[1].clone(),
        call_index: 1,
        status: ToolResultStatus::Ok,
        synthetic: false,
        content: json!({"ok":true}),
        artifact_id: None,
        created_at: 1,
    };
    let receipt = mutation::Receipt::new("instance", "snap".into(), 1, 2, Default::default());
    let mut tracker = TurnUndoTracker::new("turn");
    scheduler
        .commit_call(
            &turn,
            &Mutex::new(&mut tracker),
            (result, Some(receipt), None),
            true,
        )
        .await
        .unwrap();
    drop(turn);
    drop(diary);
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("fixture-secret"));
    let recovered = resume_session(&path, redactor).unwrap();
    let results: Vec<_> = recovered
        .events
        .iter()
        .filter_map(|event| match event {
            DiaryEvent::ToolResult {
                call_id, status, ..
            } => Some((call_id.as_str(), *status)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        [
            (ids[0].as_str(), ToolResultStatus::Interrupted),
            (ids[1].as_str(), ToolResultStatus::Ok)
        ]
    );
    assert!(recovered.events.iter().any(|event| matches!(event, DiaryEvent::TurnSnapshotRef(anchor) if anchor.snapshot_id=="snap" && anchor.last_rev==2)));
    drop(recovered);
    let original = std::fs::read(&path).unwrap();
    drop(resume_session(&path, redactor).unwrap());
    assert_eq!(original, std::fs::read(path).unwrap());
}

#[derive(Default)]
struct HeldApproval {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl FeedbackChannel for HeldApproval {
    async fn request_feedback(
        &self,
        _: crate::cards::FeedbackRequest,
        _: CancellationToken,
    ) -> DmcResult<crate::cards::FeedbackReply> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(crate::cards::FeedbackReply::new(FeedbackDecision::Denied))
    }
}

#[tokio::test]
async fn live_batch_syncs_write_and_anchor_before_unrelated_approval_returns() {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    let core = Arc::new(AppCore::open(paths.clone()).unwrap());
    core.create_instance(&crate::tests::instance("version"))
        .await
        .unwrap();
    let feedback = Arc::new(HeldApproval::default());
    let scheduler = ToolBatchScheduler::new(core.clone(), FrozenTools::build_default())
        .with_feedback_channel(feedback.clone());
    let mut diary =
        SessionDiary::create(&paths, "live", SessionScope::Global, core.redactor()).unwrap();
    let calls = [
        StreamToolCall {
            index: 0,
            id: "held".into(),
            name: "launcher__invoke".into(),
            arguments: json!({"command":"config.set_mirror_enabled","params":{"mirror_id":"bmclapi","enabled":false}}),
        },
        StreamToolCall {
            index: 1,
            id: "saved".into(),
            name: "memory__save".into(),
            arguments: json!({"scope":"instance","instance_id":"version","mode":"append","content":"committed evidence"}),
        },
    ];
    let path = diary.path().to_owned();
    let mut events = core.events().subscribe();
    let mut tracker = TurnUndoTracker::new("t");
    let running = scheduler.run_batch(
        ToolBatch {
            session_id: "live",
            turn_id: "t",
            calls: &calls,
        },
        &mut diary,
        &mut tracker,
        CancellationToken::new(),
    );
    let inspect = async {
        feedback.entered.notified().await;
        loop {
            let event = events.recv().await.unwrap();
            if event.topic == "ai.tool_settled" && event.payload["call_index"] == 1 {
                break;
            }
        }
        let recorded = crate::diary_resume::read_session(&path).unwrap();
        assert!(recorded.iter().any(|e| matches!(e, DiaryEvent::ToolCommitted {result,anchor:Some(anchor)}
            if anchor.last_rev==1 && matches!(**result,DiaryEvent::ToolResult{status:ToolResultStatus::Ok,call_index:1,..}))));
        assert!(!recorded
            .iter()
            .any(|e| matches!(e, DiaryEvent::ToolResult { .. })));
        assert!(std::fs::read_to_string(
            core.instance_dir("version")
                .unwrap()
                .join(".dmc/PROJECT.md")
        )
        .unwrap()
        .contains("committed evidence"));
        feedback.release.notify_one();
    };
    let (outcome, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(running, inspect)
    })
    .await
    .unwrap();
    let outcome = outcome.unwrap();
    assert!(matches!(
        outcome.results.as_slice(),
        [
            DiaryEvent::ToolResult {
                call_index: 0,
                status: ToolResultStatus::ApprovalDenied,
                ..
            },
            DiaryEvent::ToolResult {
                call_index: 1,
                status: ToolResultStatus::Ok,
                ..
            },
        ]
    ));
}
