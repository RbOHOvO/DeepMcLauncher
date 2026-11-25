//! 验证宿主附带崩溃运行时，模型无法启动正式实例。

use std::sync::Arc;

use dmc_core::storage::FsPaths;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::*;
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
        attached_run_id: Some("crashed_run".into()),
        profile_id: None,
        host_summary: None,
    };
    let repair = repair_context(&core, &req, &session.events).unwrap();
    let sched = ToolBatchScheduler::new(Arc::clone(&core), FrozenTools::build_default());
    let mut undo = TurnUndoTracker::new("repair_turn");
    let calls = [StreamToolCall {
        index: 0,
        id: "launch".into(),
        name: encode_tool_name("mc.launch"),
        arguments: json!({"instance_id": "formal_target"}),
    }];
    let outcome = sched
        .run_workflow_batch(
            ToolBatch {
                session_id: &req.session_id,
                turn_id: "repair_turn",
                calls: &calls,
            },
            &mut session.diary,
            &mut undo,
            CancellationToken::new(),
            repair.as_ref(),
        )
        .await
        .unwrap();
    let DiaryEvent::ToolResult {
        content, status, ..
    } = &outcome.results[0]
    else {
        panic!("缺少工具结账");
    };
    assert_eq!(*status, ToolResultStatus::Error);
    assert_eq!(content["error"]["code"], "SANDBOX_VIOLATION");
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
        attached_run_id: Some("foreign_run".into()),
        profile_id: None,
        host_summary: None,
    };
    let error = repair_context(&core, &request, &[])
        .err()
        .expect("应拒绝跨实例运行");
    assert_eq!(error.code, dmc_core::ErrorCode::SandboxViolation);
    assert_eq!(error.message, "附带的运行记录不属于当前实例。");
}
