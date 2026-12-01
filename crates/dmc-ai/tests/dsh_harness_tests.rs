//! 精简 Harness 核心能力集成测试：权限模式、手动压缩、会话删除与工作区文件列举。

mod common;

use std::fs;
use std::sync::Arc;

use dmc_ai::diary::{DiaryEvent, SessionScope, ToolResultStatus};
use dmc_ai::llm_sse::StreamToolCall;
use dmc_ai::scheduler::{ToolBatch, ToolBatchScheduler};
use dmc_ai::tools::{encode_tool_name, FrozenTools};
use dmc_ai::undo::TurnUndoTracker;
use dmc_ai::{DesktopBridge, HarnessMode};
use dmc_core::{CallRequest, ErrorCode};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use common::Fixture;

const INSTANCE: &str = "dsh-inst";

fn call(command: &str, params: Value) -> CallRequest {
    CallRequest {
        command: command.to_owned(),
        params,
        confirm_token: None,
    }
}

#[tokio::test]
async fn manual_compaction_and_session_delete_lifecycle() {
    let f = Fixture::new();
    f.instance(INSTANCE).await;
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let scope = SessionScope::Instance {
        instance_id: INSTANCE.into(),
    };
    let scope_json = serde_json::to_value(&scope).unwrap();

    let opened = bridge
        .invoke_desktop(
            call(
                "ai.session_open",
                json!({ "scope": scope_json, "session_id": "ses_dsh_compact" }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(opened["session_id"], "ses_dsh_compact");

    // 写入 3 轮对话，随后手动触发 /compact（保留最近 1 轮）。
    let mut sess = bridge
        .workbench()
        .open_session(&scope, "ses_dsh_compact")
        .unwrap();
    for i in 1..=3 {
        let turn_id = format!("t_{i}");
        sess.diary
            .append(&DiaryEvent::UserInput {
                turn_id: turn_id.clone(),
                text: format!("问题 {i}"),
                attached_run_id: None,
                mode: None,
                images: Vec::new(),
                created_at: i as i64,
            })
            .unwrap();
        sess.diary
            .append(&DiaryEvent::AssistantText {
                finish_reason: None,
                turn_id,
                text: format!("答复 {i}"),
                usage: None,
                created_at: i as i64,
            })
            .unwrap();
    }
    drop(sess);

    let compacted = bridge
        .invoke_desktop(
            call(
                "ai.session_compact",
                json!({
                    "scope": scope_json,
                    "session_id": "ses_dsh_compact",
                    "keep_recent_turns": 1
                }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(compacted["compacted"], true);
    assert!(compacted["summary_card"].is_object());

    let deleted = bridge
        .invoke_desktop(
            call(
                "ai.session_delete",
                json!({ "scope": scope_json, "session_id": "ses_dsh_compact" }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(deleted["deleted"], true);

    let list = bridge
        .invoke_desktop(
            call("ai.session_list", json!({ "scope": scope_json })),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(list["sessions"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn workspace_files_excludes_saves() {
    let f = Fixture::new();
    f.instance(INSTANCE).await;
    let inst_root = f.core.instance_dir(INSTANCE).unwrap();
    fs::create_dir_all(inst_root.join("config")).unwrap();
    fs::create_dir_all(inst_root.join("saves/world1")).unwrap();
    fs::write(inst_root.join("options.txt"), "fov:70").unwrap();
    fs::write(inst_root.join("config/sodium.json"), "{}").unwrap();
    fs::write(inst_root.join("saves/world1/level.dat"), "secret").unwrap();

    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let scope = json!({ "kind": "instance", "instance_id": INSTANCE });
    let listing = bridge
        .invoke_desktop(
            call("ai.workspace_files", json!({ "scope": scope })),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let files: Vec<&str> = listing["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(files.contains(&"options.txt"));
    assert!(files.contains(&"config/sodium.json"));
    assert!(!files.iter().any(|p| p.starts_with("saves/")));

    let tools = bridge
        .invoke_desktop(call("ai.tools_list", json!({})), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(tools["tools"].as_array().unwrap().len(), 37);
}

#[tokio::test]
async fn plan_mode_blocks_mutating_tools_and_auto_edit_approves_safe_l2() {
    let f = Fixture::new();
    f.instance(INSTANCE).await;
    let inst_root = f.core.instance_dir(INSTANCE).unwrap();
    fs::write(inst_root.join("options.txt"), "fov:70\n").unwrap();

    let scope = SessionScope::Instance {
        instance_id: INSTANCE.into(),
    };
    let wb = dmc_ai::AiWorkbench::new(Arc::clone(&f.core));
    let mut sess = wb.open_or_create_session(&scope, "ses_modes").unwrap();
    let sched = ToolBatchScheduler::new(Arc::clone(&f.core), FrozenTools::build_default());
    let mut undo = TurnUndoTracker::new("turn_plan");

    let edit_call = [StreamToolCall {
        index: 0,
        id: "call_edit".into(),
        name: encode_tool_name("workspace.edit"),
        arguments: json!({
            "instance_id": INSTANCE,
            "rel_path": "options.txt",
            "old": "fov:70",
            "new": "fov:90"
        }),
    }];
    // Plan 模式必须拦截写入工具
    let plan_out = sched
        .run_harness_batch(
            ToolBatch {
                session_id: "ses_modes",
                turn_id: "turn_plan",
                calls: &edit_call,
            },
            &mut sess.diary,
            &mut undo,
            CancellationToken::new(),
            None,
            HarnessMode::Plan,
        )
        .await
        .unwrap();
    let DiaryEvent::ToolResult {
        status, content, ..
    } = &plan_out.results[0]
    else {
        panic!("expected tool result");
    };
    assert_eq!(*status, ToolResultStatus::Error);
    assert_eq!(
        content["error"]["code"],
        ErrorCode::SandboxViolation.as_str()
    );
    assert_eq!(
        fs::read_to_string(inst_root.join("options.txt")).unwrap(),
        "fov:70\n"
    );

    // AutoEdit 模式自动放行沙盒内 L2 写操作（无需人工弹卡）
    let mut undo_auto = TurnUndoTracker::new("turn_auto");
    let auto_out = sched
        .run_harness_batch(
            ToolBatch {
                session_id: "ses_modes",
                turn_id: "turn_auto",
                calls: &edit_call,
            },
            &mut sess.diary,
            &mut undo_auto,
            CancellationToken::new(),
            None,
            HarnessMode::AutoEdit,
        )
        .await
        .unwrap();
    let DiaryEvent::ToolResult { status, .. } = &auto_out.results[0] else {
        panic!("expected tool result");
    };
    assert_eq!(*status, ToolResultStatus::Ok);
    assert_eq!(
        fs::read_to_string(inst_root.join("options.txt")).unwrap(),
        "fov:90\n"
    );
}

#[tokio::test]
async fn v2_plan_batch_settles_reads_and_rejects_clone_changes_and_indirect_aliases() {
    use dmc_ai::tools::BuiltinCatalogVersion;
    let f = Fixture::new();
    f.instance(INSTANCE).await;
    let scope = SessionScope::Instance {
        instance_id: INSTANCE.into(),
    };
    let wb = dmc_ai::AiWorkbench::new(f.core.clone());
    let sid = "bisect-plan";
    let mut sess = wb.open_or_create_session(&scope, sid).unwrap();
    let sched = ToolBatchScheduler::new(
        f.core.clone(),
        FrozenTools::for_version(BuiltinCatalogVersion::V2),
    );
    let mut undo = TurnUndoTracker::new("plan");
    let calls = [common::call(
        0,
        "instance.clone",
        json!({"instance_id":INSTANCE}),
    )];
    let created = sched
        .run_harness_batch(
            ToolBatch {
                session_id: sid,
                turn_id: "create",
                calls: &calls,
            },
            &mut sess.diary,
            &mut undo,
            CancellationToken::new(),
            None,
            HarnessMode::Default,
        )
        .await
        .unwrap();
    let DiaryEvent::ToolResult {
        content,
        status: ToolResultStatus::Ok,
        ..
    } = &created.results[0]
    else {
        panic!("clone was not created: {:?}", created.results)
    };
    let clone_id = content["clone_id"].as_str().unwrap();
    let calls = [
        common::call(
            0,
            "mod.bisect",
            json!({"clone_id":clone_id,"action":"status"}),
        ),
        common::call(
            1,
            "mod.bisect",
            json!({"clone_id":clone_id,"action":"start","baseline_run_id":"never_launched"}),
        ),
        common::call(2, "mc.preflight", json!({"clone_id":clone_id})),
        common::call(
            3,
            "launcher.invoke",
            json!({"command":"mc.preflight","params":{"clone_id":clone_id}}),
        ),
    ];
    let out = sched
        .run_harness_batch(
            ToolBatch {
                session_id: sid,
                turn_id: "plan",
                calls: &calls,
            },
            &mut sess.diary,
            &mut undo,
            CancellationToken::new(),
            None,
            HarnessMode::Plan,
        )
        .await
        .unwrap();
    assert_eq!(out.results.len(), calls.len());
    for (index, event) in out.results.iter().enumerate() {
        let DiaryEvent::ToolResult {
            status,
            call_index,
            content,
            ..
        } = event
        else {
            panic!("missing tool result")
        };
        assert_eq!(*call_index, index);
        let expected = if index % 2 == 0 {
            ToolResultStatus::Ok
        } else {
            ToolResultStatus::Error
        };
        assert_eq!(*status, expected, "{index}: {content}");
        if index == 1 {
            assert_eq!(
                content["error"]["code"],
                ErrorCode::SandboxViolation.as_str()
            );
        }
    }
}
