//! Offline regression tests for action-specific authorization, target ownership and trial cards.

use std::sync::Arc;

use dmc_core::{mc::clones::bisect::BisectRecordRequest, storage::FsPaths, AppCore};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{params, policy, AccessMode, CrashRepair, ToolBatch, ToolBatchScheduler};
use crate::cards::{AiCard, FeedbackChannel, TrialObservationCard};
use crate::diary::{DiaryEvent, FeedbackDecision, SessionDiary, SessionScope};
use crate::llm_sse::StreamToolCall;
use crate::runtime::HarnessMode;
use crate::tools::{encode_tool_name, BuiltinCatalogVersion, FrozenTools};
use crate::undo::TurnUndoTracker;

fn v2() -> FrozenTools {
    FrozenTools::for_version(BuiltinCatalogVersion::V2)
}

#[test]
fn bisect_actions_accept_only_their_exact_evidence_shape() {
    let tools = v2();
    for (action, fields, allowed) in [
        ("status", json!({}), true),
        ("status", json!({"expected_revision":1}), false),
        ("start", json!({"baseline_run_id":"run"}), true),
        (
            "start",
            json!({"baseline_run_id":"run","trial_id":"trial"}),
            false,
        ),
        (
            "record",
            json!({"campaign_id":"id","expected_revision":1,"trial_id":"t","trial_run_id":"r"}),
            true,
        ),
        (
            "record",
            json!({"campaign_id":"id","expected_revision":1,"trial_id":"t"}),
            false,
        ),
        (
            "reset",
            json!({"campaign_id":"id","expected_revision":1}),
            true,
        ),
        (
            "reset",
            json!({"campaign_id":"id","expected_revision":1,"player":"reproduced"}),
            false,
        ),
        ("invalid", json!({}), false),
    ] {
        let mut args = fields;
        args["action"] = json!(action);
        args["clone_id"] = json!("clone_test");
        assert_eq!(
            params::validate(&tools, "mod__bisect", &args).is_ok(),
            allowed,
            "{args}"
        );
        assert_eq!(
            policy::effective_access(&tools, "mod.bisect", &args) == AccessMode::ReadOnly,
            action == "status"
        );
    }
    for name in ["mc.preflight", "mod.bisect"] {
        for tools in [&tools, &FrozenTools::build_default()] {
            assert!(policy::validate_launcher_command(tools, name).is_err());
        }
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    scheduler: ToolBatchScheduler,
    diary: SessionDiary,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let core = Arc::new(
            AppCore::open(FsPaths::from_roots(
                dir.path().join("app"),
                dir.path().join("data"),
            ))
            .unwrap(),
        );
        core.create_instance(&crate::tests::instance("formal"))
            .await
            .unwrap();
        let workbench = crate::AiWorkbench::new(core.clone());
        let session = workbench
            .open_or_create_session(&SessionScope::Global, "branch")
            .unwrap();
        Self {
            _dir: dir,
            scheduler: ToolBatchScheduler::new(core, v2()),
            diary: session.diary,
        }
    }

    async fn call(
        &mut self,
        command: &str,
        args: Value,
        mode: HarnessMode,
        repair: Option<&CrashRepair>,
    ) -> Value {
        let turn = ulid::Ulid::new().to_string();
        let calls = [StreamToolCall {
            index: 0,
            id: "call".into(),
            name: encode_tool_name(command),
            arguments: args,
        }];
        let sid = self
            .diary
            .path()
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let batch = ToolBatch {
            session_id: &sid,
            turn_id: &turn,
            calls: &calls,
        };
        let result = self
            .scheduler
            .run_harness_batch(
                batch,
                &mut self.diary,
                &mut TurnUndoTracker::new(&turn),
                CancellationToken::new(),
                repair,
                mode,
            )
            .await
            .unwrap();
        let DiaryEvent::ToolResult { content, .. } = &result.results[0] else {
            panic!("no settlement")
        };
        content.clone()
    }
}

#[tokio::test]
async fn repair_and_plan_respect_real_clone_targets_through_both_dispatch_routes() {
    let mut f = Fixture::new().await;
    let formal = json!({"instance_id":"formal"});
    let mut repair = CrashRepair {
        instance_id: Some("formal".into()),
        clone_ids: Default::default(),
    };
    let clone = f
        .call(
            "instance.clone",
            formal.clone(),
            HarnessMode::Default,
            Some(&repair),
        )
        .await["clone_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let foreign = f
        .scheduler
        .core
        .create_instance_clone("formal")
        .await
        .unwrap()
        .clone_id;
    repair.clone_ids.insert(clone.clone());
    let status = |id: &str| json!({"clone_id":id,"action":"status"});
    assert_eq!(
        f.call("mod.bisect", status(&clone), HarnessMode::Plan, None)
            .await["phase"],
        "idle"
    );
    assert_eq!(
        f.call("mod.bisect", status(&foreign), HarnessMode::Plan, None)
            .await["error"]["code"],
        "SANDBOX_VIOLATION"
    );
    let blocked = f
        .call(
            "mod.bisect",
            json!({"clone_id":clone,"action":"start","baseline_run_id":"missing"}),
            HarnessMode::Plan,
            None,
        )
        .await;
    assert_eq!(blocked["error"]["code"], "SANDBOX_VIOLATION");
    for (inner, target) in [
        ("workspace.write", formal.clone()),
        ("workspace.write", json!({"clone_id":foreign})),
        (
            "instance.update",
            json!({"clone_id":clone,"instance_id":"formal"}),
        ),
    ] {
        let mut fields = target;
        fields["rel_path"] = json!("config/test.toml");
        fields["text"] = json!("test");
        assert_eq!(
            f.call(
                "launcher.invoke",
                json!({"command":inner,"params":fields}),
                HarnessMode::AutoEdit,
                Some(&repair)
            )
            .await["error"]["code"],
            "SANDBOX_VIOLATION"
        );
    }

    f.scheduler
        .core
        .db()
        .unwrap()
        .insert_run_starting("trial", "formal", Some(&clone))
        .unwrap();
    f.scheduler
        .core
        .db()
        .unwrap()
        .mark_run_exited("trial")
        .unwrap();
    for target in [
        json!({"instance_id":"formal","run_id":"trial"}),
        json!({"clone_id":foreign,"run_id":"trial"}),
    ] {
        assert_eq!(
            f.call("mc.preflight", target, HarnessMode::Plan, None)
                .await["error"]["code"],
            "INVALID_PARAMS"
        );
    }
    assert_eq!(
        f.call("mc.preflight", formal, HarnessMode::Plan, None)
            .await["status"],
        "OK"
    );
    assert_eq!(f.call("launcher.invoke",json!({"command":"workspace.write","params":{"run_id":"trial","rel_path":"config/x","text":"x"}}),HarnessMode::Default,Some(&repair)).await["error"]["code"],"SANDBOX_VIOLATION");
}

#[tokio::test]
async fn nonrepair_fork_cannot_write_launch_apply_or_discard_its_parents_clone() {
    let mut f = Fixture::new().await;
    let clone = f
        .call(
            "instance.clone",
            json!({"instance_id":"formal"}),
            HarnessMode::Default,
            None,
        )
        .await["clone_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let workbench = crate::AiWorkbench::new(f.scheduler.core.clone());
    let end = crate::diary_resume::read_session(f.diary.path())
        .unwrap()
        .len()
        - 1;
    f.diary = workbench
        .fork_session(&SessionScope::Global, "branch", end as u64, "child")
        .await
        .unwrap()
        .diary;
    for (cmd, args) in [
        ("instance.discard_clone", json!({"clone_id":clone})),
        ("instance.apply_clone", json!({"clone_id":clone})),
        ("mc.launch", json!({"clone_id":clone})),
        (
            "launcher.invoke",
            json!({"command":"workspace.write","params":{"clone_id":clone,"rel_path":"config/foreign","text":"unsafe"}}),
        ),
        (
            "mod.bisect",
            json!({"clone_id":clone,"action":"start","baseline_run_id":"baseline"}),
        ),
    ] {
        assert_eq!(
            f.call(cmd, args, HarnessMode::AutoEdit, None).await["error"]["code"],
            "SANDBOX_VIOLATION",
            "{cmd}"
        );
    }
    assert!(f
        .scheduler
        .core
        .diff_instance_clone(&clone)
        .await
        .unwrap()
        .entries
        .is_empty());
    f.diary = workbench
        .resume_session(&SessionScope::Global, "branch")
        .unwrap()
        .diary;
    assert!(f
        .call(
            "instance.discard_clone",
            json!({"clone_id":clone}),
            HarnessMode::Default,
            None
        )
        .await
        .get("error")
        .is_none());
    assert!(f.scheduler.core.diff_instance_clone(&clone).await.is_err());
}

#[tokio::test]
async fn observation_hub_binds_one_valid_choice_to_one_pending_request() {
    use dmc_core::{security::Redactor, EventBus};
    let hub = crate::desktop_bridge::DesktopFeedbackHub::new(
        EventBus::default(),
        Arc::new(Redactor::with_home("")),
    );
    let trial = BisectRecordRequest {
        clone_id: "clone".into(),
        campaign_id: "campaign".into(),
        expected_revision: 1,
        trial_id: "trial".into(),
        trial_run_id: "run".into(),
    };
    let request = super::feedback::make_request(
        "session",
        "turn",
        AiCard::TrialObservation(TrialObservationCard::new(trial)),
    );
    let id = request.request_id.clone();
    let wire = serde_json::to_value(&request).unwrap();
    let restored = serde_json::from_value(wire.clone()).unwrap();
    let mut pending = std::pin::pin!(hub.request_feedback(restored, CancellationToken::new()));
    assert!(futures_util::poll!(&mut pending).is_pending());
    assert_eq!(wire["card"]["kind"], "trial_observation");
    assert_eq!(wire["card"]["card"]["expected_revision"], 1);
    assert_eq!(
        wire["card"]["card"]["choices"],
        json!(["reproduced", "not_reproduced", "inconclusive"])
    );
    assert!(!hub
        .resolve_ai_feedback("another", FeedbackDecision::Approved, None)
        .unwrap());
    for items in [
        None,
        Some(vec![]),
        Some(vec!["guessed".into()]),
        Some(vec!["reproduced".into(), "inconclusive".into()]),
    ] {
        assert!(hub
            .resolve_ai_feedback(&id, FeedbackDecision::Approved, items)
            .is_err());
        assert_eq!(hub.pending_count(), 1);
    }
    let choice = Some(vec!["not_reproduced".into()]);
    assert!(hub
        .resolve_ai_feedback(&id, FeedbackDecision::Approved, choice.clone())
        .unwrap());
    assert_eq!(pending.await.unwrap().selected_items, choice);
    assert!(!hub
        .resolve_ai_feedback(&id, FeedbackDecision::Approved, choice)
        .unwrap());
}

#[tokio::test]
async fn large_preflight_keeps_group_counts_and_writes_full_redacted_evidence() {
    use dmc_core::content::{
        crash::LogDiagnosticGroup,
        preflight::{Confidence, PreflightFinding, PreflightRequest, Severity},
    };
    let f = Fixture::new().await;
    let core = &f.scheduler.core;
    let mut report = core
        .preflight(
            PreflightRequest {
                instance_id: Some("formal".into()),
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    core.redactor().register("test", "private-fixture-key");
    report.coverage.partial = true;
    report
        .coverage
        .skipped_checks
        .push("missing_metadata".into());
    for index in 0..200 {
        report.findings.push(PreflightFinding {
            code: "RENDERER_STACK_CONFLICT".into(),
            severity: Severity::Error,
            confidence: Confidence::Confirmed,
            subjects: vec![format!("mods/diagnostic-{index}.jar")],
            evidence: vec![],
            action_hint_zh: "private-fixture-key".into(),
        });
    }
    report.log_groups.push(LogDiagnosticGroup {
        kind: "mixin".into(),
        signature: "stable".into(),
        count: 500,
        sources: vec!["latest.log".into()],
        first_line: 1,
        last_line: 500,
        sample: "private-fixture-key".into(),
        cause_chain: vec![],
        frames: vec![],
        mixin_context: vec![],
    });
    let mut output = super::evidence::preflight(&report, Some("run")).unwrap();
    let detail = output.detail.take().unwrap();
    let summary = &mut output.value;
    let id = super::evidence::store(core, "branch", "mc.preflight", detail, summary)
        .await
        .unwrap()
        .unwrap();
    assert!(serde_json::to_vec(summary).unwrap().len() <= 2048);
    assert_eq!(summary["status"], "OK");
    assert_eq!(summary["log_groups"][0]["count"], 500);
    assert!(summary["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["code"] == "RENDERER_STACK_CONFLICT"
            && f["count"] == 200
            && f["severity"] == "error"));
    assert!(summary["coverage"]["skipped_checks"]
        .as_array()
        .unwrap()
        .contains(&json!("missing_metadata")));
    let store = core.artifact_store().unwrap();
    let matches = store
        .read_artifact_page_filtered("branch", &id, 0, 2, Some("diagnostic-199"))
        .unwrap();
    assert_eq!(matches.total_lines, 1);
    assert!(store
        .read_artifact_page_filtered("branch", &id, 0, 2, Some("private-fixture-key"))
        .unwrap()
        .lines
        .is_empty());
    assert!(store
        .read_artifact_page_filtered("other", &id, 0, 2, None)
        .is_err());
}
