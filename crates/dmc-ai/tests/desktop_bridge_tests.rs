//! `DesktopBridge`、不可伪造 L3/卡片审批中心、11 条 `ai.*` 指令与确定性 Schema 全链路集成测试。

mod common;
#[path = "desktop_bridge/hardening.rs"]
mod hardening;

use std::sync::Arc;
use std::time::Duration;

use dmc_ai::cards::BlueprintCard;
use dmc_ai::diary::SessionScope;
use dmc_ai::{
    export_ai_command_schemas, export_desktop_command_schemas, DesktopBridge, FeedbackDecision,
    TOPIC_AI_FEEDBACK_REQUESTED, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED,
};
use dmc_core::mc::clones::CloneVerificationStatus;
use dmc_core::{
    CallRequest, DispatchChannel, ErrorCode, L3ApprovalHandler, L3ApprovalRequest, L3Decision,
};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use common::Fixture;

const INSTANCE: &str = "bridge-inst";

fn call_req(command: &str, params: Value) -> CallRequest {
    CallRequest {
        command: command.to_owned(),
        params,
        confirm_token: None,
    }
}

#[tokio::test]
async fn l3_approval_hub_publishes_events_shares_http_popup_times_out_and_blocks_spoofing() {
    let f = Fixture::new();
    f.instance("inst-deny").await;
    f.instance("inst-http").await;
    let bridge = DesktopBridge::new(Arc::clone(&f.core));

    // 1. Desktop UI channel triggers L3 popup -> human denies -> ApprovalDenied.
    let mut rx = f.core.events().subscribe();
    let b_deny = bridge.clone();
    let resolver = tokio::spawn(async move {
        loop {
            let env = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            if env.topic == TOPIC_DESKTOP_L3_APPROVAL_REQUESTED {
                assert_eq!(env.payload["channel"], "desktop_ui");
                assert_eq!(env.payload["command"], "instance.delete");
                assert_eq!(env.payload["fixed_timeout_secs"], 60);
                let req_id = env.payload["request_id"].as_str().unwrap();
                assert_eq!(b_deny.pending_l3_approvals()[0].request_id, req_id);
                assert_eq!(b_deny.approval_hub().pending_l3_approvals().len(), 1);
                assert!(b_deny
                    .resolve_l3_approval(req_id, L3Decision::Denied)
                    .unwrap());
                assert!(b_deny.pending_l3_approvals().is_empty());
                break;
            }
        }
    });
    let err = bridge
        .invoke_desktop(
            call_req("instance.delete", json!({ "instance_id": "inst-deny" })),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    resolver.await.unwrap();
    assert_eq!(err.code, ErrorCode::ApprovalDenied);
    assert!(f.core.load_instance("inst-deny").is_ok());

    // 2. External CLI over LocalHttpApi shares DesktopApprovalHub -> human approves in desktop UI.
    let http_disp = bridge.local_http_dispatcher();
    let mut rx2 = f.core.events().subscribe();
    let b_ok = bridge.clone();
    let http_resolver = tokio::spawn(async move {
        loop {
            let env = tokio::time::timeout(Duration::from_secs(5), rx2.recv())
                .await
                .unwrap()
                .unwrap();
            if env.topic == TOPIC_DESKTOP_L3_APPROVAL_REQUESTED {
                assert_eq!(env.payload["channel"], "local_http_api");
                let req_id = env.payload["request_id"].as_str().unwrap();
                assert!(b_ok
                    .resolve_l3_approval(req_id, L3Decision::Approved)
                    .unwrap());
                break;
            }
        }
    });
    http_disp
        .dispatch(
            call_req("instance.delete", json!({ "instance_id": "inst-http" })),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    http_resolver.await.unwrap();
    assert_eq!(
        f.core.load_instance("inst-http").unwrap_err().code,
        ErrorCode::NotFound
    );

    // 3. Server-enforced timeout cleans up pending map and returns Timeout.
    let timeout_decision = bridge
        .approval_hub()
        .request_approval(L3ApprovalRequest {
            channel: DispatchChannel::DesktopUi,
            command: "instance.delete".into(),
            origin_session_id: None,
            origin_turn_id: None,
            require_typed_confirmation: true,
            target_summary: "inst-deny".into(),
            risk_summary: "timeout test".into(),
            fixed_timeout_secs: 1,
        })
        .await
        .unwrap();
    assert_eq!(timeout_decision, L3Decision::Timeout);
    assert_eq!(bridge.approval_hub().pending_count(), 0);
    assert!(!bridge
        .resolve_l3_approval("l3_nonexistent", L3Decision::Approved)
        .unwrap());

    // 4. Physical anti-spoofing: neither HTTP nor invoke_desktop accepts approval resolution RPCs.
    for cmd in [
        "security.approval_reply",
        "confirm_l3",
        "ai.resolve_l3_approval",
        "ai.resolve_ai_feedback",
        "ai.approve",
    ] {
        let e1 = bridge
            .invoke_desktop(call_req(cmd, json!({})), CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(e1.code, ErrorCode::ApprovalDenied, "{cmd}");
        let e2 = http_disp
            .dispatch(call_req(cmd, json!({})), CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            matches!(e2.code, ErrorCode::ApprovalDenied | ErrorCode::NotFound),
            "{cmd}: {:?}",
            e2.code
        );
    }
}

#[tokio::test]
async fn ai_feedback_hub_and_clone_diff_card_evaluate_amber_partial_selection() {
    let f = Fixture::new();
    f.instance(INSTANCE).await;
    let bridge = DesktopBridge::new(Arc::clone(&f.core));

    // Blueprint feedback card roundtrip via DesktopFeedbackHub.
    let mut session = bridge
        .workbench()
        .open_or_create_session(&SessionScope::Global, "ses_bp")
        .unwrap();
    let mut rx = f.core.events().subscribe();
    let b_fb = bridge.clone();
    let fb_worker = tokio::spawn(async move {
        loop {
            let env = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            if env.topic == TOPIC_AI_FEEDBACK_REQUESTED {
                assert_eq!(env.payload["card"]["kind"], "blueprint");
                let req_id = env.payload["request_id"].as_str().unwrap();
                assert_eq!(b_fb.pending_ai_feedbacks()[0].request_id, req_id);
                assert_eq!(b_fb.feedback_hub().pending_ai_feedbacks().len(), 1);
                assert!(b_fb
                    .resolve_ai_feedback(
                        req_id,
                        FeedbackDecision::Approved,
                        Some(vec!["step-1".into()])
                    )
                    .unwrap());
                assert!(b_fb.pending_ai_feedbacks().is_empty());
                break;
            }
        }
    });
    let reply = bridge
        .workbench()
        .confirm_blueprint(
            &mut session,
            "turn_bp",
            BlueprintCard {
                title: "机械动力生存包".into(),
                mc_version: "1.21.1".into(),
                loader: "fabric".into(),
                steps: vec!["安装 Fabric API".into(), "安装 Create".into()],
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    fb_worker.await.unwrap();
    assert_eq!(reply.decision, FeedbackDecision::Approved);
    assert_eq!(reply.selected_items, Some(vec!["step-1".to_owned()]));
    assert_eq!(bridge.feedback_hub().pending_count(), 0);
    drop(session);

    // Clone diff card: full selection is VerifiedFull; partial selection triggers amber warning.
    let clone = f.core.create_instance_clone(INSTANCE).await.unwrap();
    f.core
        .workspace_write_clone(INSTANCE, &clone.clone_id, "config/a.toml", "a = 1")
        .await
        .unwrap();
    f.core
        .workspace_write_clone(INSTANCE, &clone.clone_id, "config/b.toml", "b = 2")
        .await
        .unwrap();
    common::verify_trial(
        &f,
        INSTANCE,
        &clone.clone_id,
        "run_ok",
        &["config/settings.toml", "config/a.toml", "config/b.toml"],
    )
    .await;

    let full = bridge
        .invoke_desktop(
            call_req(
                "ai.evaluate_clone_diff_card",
                json!({ "clone_id": clone.clone_id }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        full["selection"]["verification_status"],
        serde_json::to_value(CloneVerificationStatus::VerifiedFull).unwrap()
    );

    let partial = bridge
        .invoke_desktop(
            call_req(
                "ai.evaluate_clone_diff_card",
                json!({
                    "clone_id": clone.clone_id,
                    "selected_paths": ["config/a.toml"]
                }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        partial["selection"]["verification_status"],
        serde_json::to_value(CloneVerificationStatus::UnverifiedPartialSelection).unwrap()
    );
    assert!(partial["selection"]["warning_zh"]
        .as_str()
        .unwrap()
        .contains("未经试启动验证"));
}

#[test]
fn export_desktop_command_schemas_merges_core_and_ai_with_byte_determinism() {
    let ai_only = export_ai_command_schemas(None).unwrap();
    let expected_commands = [
        "ai.presets_list",
        "ai.presets_upsert",
        "ai.presets_delete",
        "ai.profile_list",
        "ai.profile_upsert",
        "ai.profile_delete",
        "ai.profile_test",
        "ai.profile_models",
        "ai.session_list",
        "ai.session_open",
        "ai.session_fork",
        "ai.session_delete",
        "ai.session_compact",
        "ai.session_search",
        "ai.read_image",
        "ai.memory_get",
        "ai.memory_set",
        "ai.send_message",
        "ai.cancel",
        "ai.undo_turn",
        "ai.undo_status",
        "ai.evaluate_clone_diff_card",
        "ai.workspace_files",
        "ai.tools_list",
        "ai.plugins_get",
        "ai.mcp_upsert",
        "ai.mcp_delete",
        "ai.mcp_toggle",
        "ai.mcp_test",
        "ai.skill_upsert",
        "ai.skill_delete",
        "ai.skill_toggle",
    ];
    assert_eq!(ai_only.len(), expected_commands.len());
    for expected in expected_commands {
        assert!(ai_only.contains_key(expected), "missing {expected}");
    }

    let first = export_desktop_command_schemas(None).unwrap();
    let second = export_desktop_command_schemas(None).unwrap();
    assert!(first.contains_key("instance.list"));
    assert!(first.contains_key("mc.launch"));
    assert!(first.contains_key("ai.send_message"));
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&second).unwrap()
    );
    assert_eq!(
        export_desktop_command_schemas(Some("ai.cancel"))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        export_desktop_command_schemas(Some("instance.list"))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        export_desktop_command_schemas(Some("ai.unknown_cmd"))
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}
