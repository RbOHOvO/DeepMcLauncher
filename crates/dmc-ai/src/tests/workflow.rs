//! 验证排错意图持久化、分叉边界与正式实例启动禁令。

use std::sync::Arc;

use dmc_core::storage::FsPaths;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::desktop_schema::AiSendMessageParams;
use crate::runtime::{RunTurnRequest, RunTurnStatus};
use crate::scheduler::{ToolBatch, ToolBatchScheduler};
use crate::tools::{encode_tool_name, FrozenTools};
use crate::undo::TurnUndoTracker;

#[tokio::test]
async fn attached_run_blocks_formal_launch_before_resolving_instance() {
    let temp = tempfile::tempdir().unwrap();
    let core = Arc::new(
        AppCore::open(FsPaths::from_roots(
            temp.path().join("app"),
            temp.path().join("data"),
        ))
        .unwrap(),
    );
    let scope = SessionScope::Global;
    let mut session = crate::AiWorkbench::new(Arc::clone(&core))
        .open_or_create_session(&scope, "repair_session")
        .unwrap();
    let req = RunTurnRequest {
        session_id: "repair_session".into(),
        scope,
        text: "修复崩溃".into(),
        images: Vec::new(),
        attached_run_id: Some("crashed_run".into()),
        profile_id: None,
        host_summary: None,
        mode: crate::HarnessMode::Default,
        effort: crate::ReasoningEffort::Auto,
    }
    .with_repair_mode(false);
    let repair = repair_context(&core, &req, &session.events).unwrap();
    assert_blocks_formal_launch(&core, &mut session, repair.as_ref(), "repair_session").await;
}

async fn assert_blocks_formal_launch(
    core: &Arc<AppCore>,
    session: &mut ResumedSession,
    repair: Option<&CrashRepair>,
    session_id: &str,
) {
    let sched = ToolBatchScheduler::new(Arc::clone(core), FrozenTools::build_default());
    let turn_id = format!("repair_probe_{}", ulid::Ulid::new());
    let mut undo = TurnUndoTracker::new(&turn_id);
    let calls = [
        StreamToolCall {
            index: 0,
            id: "launch".into(),
            name: encode_tool_name("mc.launch"),
            arguments: json!({"instance_id": "formal_target"}),
        },
        StreamToolCall {
            index: 1,
            id: "write".into(),
            name: encode_tool_name("launcher.invoke"),
            arguments: json!({"command":"workspace.write", "params":{"instance_id":"formal_target","rel_path":"config/unsafe.txt","text":"unsafe"}}),
        },
    ];
    let outcome = sched
        .run_workflow_batch(
            ToolBatch {
                session_id,
                turn_id: &turn_id,
                calls: &calls,
            },
            &mut session.diary,
            &mut undo,
            CancellationToken::new(),
            repair,
        )
        .await
        .unwrap();
    for event in &outcome.results {
        let DiaryEvent::ToolResult {
            content, status, ..
        } = event
        else {
            panic!("缺少工具结账");
        };
        assert_eq!(*status, ToolResultStatus::Error);
        assert_eq!(content["error"]["code"], "SANDBOX_VIOLATION");
    }
    assert!(undo.turn_ref("formal_target").is_none());
    assert!(core
        .db()
        .unwrap()
        .list_active_for_instance("formal_target")
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn attached_run_from_another_instance_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        temp.path().join("app"),
        temp.path().join("data"),
    ))
    .unwrap();
    let db = core.db().unwrap();
    db.insert_run_starting("foreign_run", "other_instance", None)
        .unwrap();
    db.mark_run_exited("foreign_run").unwrap();
    let request = RunTurnRequest {
        session_id: "repair_session".into(),
        scope: SessionScope::Instance {
            instance_id: "current_instance".into(),
        },
        text: "修复崩溃".into(),
        images: Vec::new(),
        attached_run_id: Some("foreign_run".into()),
        profile_id: None,
        host_summary: None,
        mode: crate::HarnessMode::Default,
        effort: crate::ReasoningEffort::Auto,
    }
    .with_repair_mode(false);
    let error = repair_context(&core, &request, &[])
        .err()
        .expect("应拒绝跨实例运行");
    assert_eq!(error.code, dmc_core::ErrorCode::SandboxViolation);
    assert_eq!(error.message, "附带的运行记录不属于当前实例。");
}

#[tokio::test]
async fn instance_repair_survives_resume_fork_and_first_turn_retry() {
    assert_resume_and_fork(
        SessionScope::Instance {
            instance_id: "formal_target".into(),
        },
        None,
    )
    .await;
}

#[tokio::test]
async fn global_attached_repair_survives_followup_and_first_turn_retry_without_run() {
    assert_resume_and_fork(SessionScope::Global, Some("baseline")).await;
}

async fn assert_resume_and_fork(scope: SessionScope, attached: Option<&str>) {
    let temp = tempfile::tempdir().unwrap();
    let core = Arc::new(
        AppCore::open(FsPaths::from_roots(
            temp.path().join("app"),
            temp.path().join("data"),
        ))
        .unwrap(),
    );
    core.create_instance(&crate::tests::instance("formal_target"))
        .await
        .unwrap();
    core.mutate_config(|config| {
        config.ai_enabled = true;
        config.ai_profiles = vec![dmc_core::AiProfileMeta {
            cred_key: String::new(),
            ..crate::tests::profile(dmc_core::ReasoningReplayPolicy::Auto)
        }];
        Ok(())
    })
    .await
    .unwrap();
    let workbench = AiWorkbench::new(Arc::clone(&core));
    if let Some(run) = attached {
        let db = core.db().unwrap();
        db.insert_run_starting(run, "formal_target", None).unwrap();
        db.mark_run_exited(run).unwrap();
    }
    let session_id = "repair_session";
    let request = RunTurnRequest {
        session_id: session_id.into(),
        scope: scope.clone(),
        text: "修复崩溃".into(),
        images: Vec::new(),
        attached_run_id: None,
        profile_id: None,
        host_summary: None,
        mode: crate::HarnessMode::Default,
        effort: crate::ReasoningEffort::Auto,
    };

    let mut session = workbench
        .open_or_create_session(&scope, session_id)
        .unwrap();
    let mut initial = request.clone().with_repair_mode(attached.is_none());
    if matches!(scope, SessionScope::Global) {
        let error = repair_context(&core, &request.clone().with_repair_mode(true), &[])
            .err()
            .unwrap();
        assert_eq!(error.code, dmc_core::ErrorCode::InvalidParams);
    }
    initial.request.attached_run_id = attached.map(str::to_owned);
    let repair = repair_context(&core, &initial, &session.events).unwrap();
    assert_eq!(
        repair.as_ref().unwrap().instance_id.as_deref(),
        Some("formal_target")
    );
    assert_blocks_formal_launch(&core, &mut session, repair.as_ref(), session_id).await;
    drop(session);

    // 进入实际运行时并落盘，在请求模型前取消以保持测试离线。
    let cancel = CancellationToken::new();
    cancel.cancel();
    let outcome = workbench.run_turn(initial, cancel).await.unwrap();
    assert_eq!(outcome.status, RunTurnStatus::Cancelled);
    let mut session = workbench.resume_session(&scope, session_id).unwrap();
    assert!(session.events.iter().any(|event| matches!(event,
        DiaryEvent::RepairModeEnabled { turn_id, instance_id, .. } if turn_id == &outcome.turn_id && instance_id.as_deref() == Some("formal_target")
    )));
    let next = request.with_repair_mode(false);
    let repair = repair_context(&core, &next, &session.events).unwrap();
    assert_eq!(
        repair.as_ref().unwrap().instance_id.as_deref(),
        Some("formal_target")
    );
    assert_blocks_formal_launch(&core, &mut session, repair.as_ref(), session_id).await;
    session.refresh_events().unwrap();
    let fork_from = (session.events.len() - 1) as u64;
    let user_seq = session
        .events
        .iter()
        .position(|event| {
            matches!(event,
                DiaryEvent::UserInput { turn_id, .. } if turn_id == &outcome.turn_id
            )
        })
        .unwrap() as u64;
    drop(session);

    for (id, seq) in [
        ("repair_fork", fork_from),
        ("first_turn_retry", user_seq - 1),
    ] {
        let mut fork = workbench
            .fork_session(&scope, session_id, seq, id)
            .await
            .unwrap();
        let fresh_turn = RunTurnRequest {
            session_id: id.into(),
            ..next.request.clone()
        }
        .with_repair_mode(false);
        let repair = repair_context(&core, &fresh_turn, &fork.events)
            .unwrap()
            .unwrap();
        assert_eq!(repair.instance_id.as_deref(), Some("formal_target"));
        assert_blocks_formal_launch(&core, &mut fork, Some(&repair), id).await;
    }

    let legacy: DiaryEvent = serde_json::from_value(json!({
        "type":"repair_mode_enabled","turn_id":"legacy","created_at":1
    }))
    .unwrap();
    if let SessionScope::Instance { .. } = scope {
        assert!(repair_context(&core, &next, &[legacy]).unwrap().is_some());
    }
}

#[test]
fn repair_mode_is_an_optional_strict_desktop_parameter() {
    let mut json = json!({
        "scope": { "kind": "instance", "instance_id": "formal_target" },
        "session_id": "repair_session", "text": "修复崩溃"
    });
    assert!(
        !serde_json::from_value::<AiSendMessageParams>(json.clone())
            .unwrap()
            .repair_mode
    );
    json["repair_mode"] = json!(true);
    let params = serde_json::from_value::<AiSendMessageParams>(json.clone()).unwrap();
    assert!(params.repair_mode);
    assert!(params.attached_run_id.is_none());
    json["unknown"] = json!(true);
    assert!(serde_json::from_value::<AiSendMessageParams>(json).is_err());
}
