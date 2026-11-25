//! 桌面桥接在本机 HTTP 模型服务下的在线全链路用例。

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::State,
    http::{header::CONTENT_TYPE, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use dmc_ai::diary::{DiaryEvent, SessionScope, ToolResultStatus};
use dmc_ai::{DesktopBridge, FeedbackDecision, TOPIC_AI_FEEDBACK_REQUESTED};
use dmc_core::{CallRequest, TOPIC_AI_STREAM_DELTA};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::common::Fixture;

const INSTANCE: &str = "bridge-inst";

fn call_req(command: &str, params: Value) -> CallRequest {
    CallRequest {
        command: command.to_owned(),
        params,
        confirm_token: None,
    }
}

#[tokio::test]
async fn profile_crud_encrypts_api_key_in_vault_never_leaks_plaintext_and_runs_probe() {
    let f = Fixture::new();
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let secret = "sk-live-top-secret-key-888888";

    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap| async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            if auth == format!("Bearer {secret}") {
                (StatusCode::OK, Json(json!({ "id": "probe-ok" }))).into_response()
            } else {
                (StatusCode::UNAUTHORIZED, "unauthorized").into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let upserted = bridge
        .invoke_desktop(
            call_req(
                "ai.profile_upsert",
                json!({
                    "id": "deepseek_main",
                    "name": "DeepSeek Reasoner",
                    "base_url": base_url,
                    "model_id": "deepseek-reasoner",
                    "context_window": 65536,
                    "is_active": true,
                    "api_key": secret,
                }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(upserted["has_api_key"], true);
    assert!(!upserted.to_string().contains(secret));

    let raw_toml =
        fs::read_to_string(Fixture::paths(&f._temp).app_dir.join("config.toml")).unwrap();
    assert!(!raw_toml.contains(secret));
    assert!(raw_toml.contains("ai_profile:deepseek_main"));
    let cred_key = f.core.config_snapshot().await.ai_profiles[0]
        .cred_key
        .clone();
    assert!(cred_key.starts_with("ai_profile:deepseek_main:"));

    // Updating non-secret metadata without resending api_key preserves existing vault key.
    let updated = bridge
        .invoke_desktop(
            call_req(
                "ai.profile_upsert",
                json!({
                    "id": "deepseek_main",
                    "name": "DeepSeek Reasoner 128K",
                    "base_url": base_url,
                    "model_id": "deepseek-reasoner",
                    "context_window": 131072,
                    "is_active": true,
                }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(updated["has_api_key"], true);
    assert_eq!(updated["context_window"], 131072);

    let listed = bridge
        .invoke_desktop(
            call_req("ai.profile_list", json!({})),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(listed["profiles"][0]["has_api_key"], true);
    assert!(!listed.to_string().contains(secret));

    let probe_ok = bridge
        .invoke_desktop(
            call_req("ai.profile_test", json!({ "id": "deepseek_main" })),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(probe_ok["ok"], true);

    let probe_bad = bridge
        .invoke_desktop(
            call_req(
                "ai.profile_test",
                json!({
                    "base_url": base_url,
                    "model_id": "deepseek-reasoner",
                    "api_key": "wrong-key",
                }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(probe_bad["ok"], false);
    assert!(probe_bad["message"].as_str().unwrap().contains("401"));

    let deleted = bridge
        .invoke_desktop(
            call_req("ai.profile_delete", json!({ "id": "deepseek_main" })),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(deleted["deleted"], true);
    assert!(f.core.vault().unwrap().get(&cred_key).unwrap().is_none());

    srv.abort();
}

#[tokio::test]
async fn session_open_resume_send_stream_fork_cancel_and_undo_work_end_to_end() {
    let f = Fixture::new();
    let root = f.instance(INSTANCE).await;
    let bridge = DesktopBridge::new(Arc::clone(&f.core));

    let step = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(step): State<Arc<std::sync::atomic::AtomicUsize>>, Json(body): Json<Value>| async move {
                let last_user = body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .rev()
                    .find(|m| m["role"] == "user")
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                if last_user.starts_with("慢速流测试") {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    return (StatusCode::OK, "data: [DONE]\n\n").into_response();
                }
                let n = step.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let frame = if n == 0 {
                    json!({
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_edit",
                                    "type": "function",
                                    "function": {
                                        "name": "workspace__edit",
                                        "arguments": json!({
                                            "instance_id": INSTANCE,
                                            "rel_path": "config/settings.toml",
                                            "old": "value = 0",
                                            "new": "value = 42"
                                        }).to_string()
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }]
                    })
                } else {
                    json!({
                        "choices": [{
                            "index": 0,
                            "delta": { "content": "已完成配置调整\n" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 50, "completion_tokens": 10, "total_tokens": 60 }
                    })
                };
                (
                    [(CONTENT_TYPE, "text/event-stream")],
                    format!("data: {frame}\n\ndata: [DONE]\n\n"),
                )
                    .into_response()
            }),
        )
        .with_state(Arc::clone(&step));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    bridge
        .invoke_desktop(
            call_req(
                "ai.profile_upsert",
                json!({
                    "id": "mock_llm",
                    "name": "Mock",
                    "base_url": base_url,
                    "model_id": "gpt-4o-mini",
                    "is_active": true,
                    "api_key": "sk-mock-123",
                }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let scope = json!({ "kind": "instance", "instance_id": INSTANCE });
    let opened = bridge
        .invoke_desktop(
            call_req("ai.session_open", json!({ "scope": scope })),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let session_id = opened["session_id"].as_str().unwrap().to_owned();
    assert_eq!(opened["can_undo"], false);

    // Auto-approve the L2 ApprovalCard for formal workspace.edit while listening for stream deltas.
    let mut rx = f.core.events().subscribe();
    let b_approve = bridge.clone();
    let saw_stream = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_stream_bg = Arc::clone(&saw_stream);
    let event_worker = tokio::spawn(async move {
        while let Ok(env) = rx.recv().await {
            if env.topic == TOPIC_AI_FEEDBACK_REQUESTED {
                let id = env.payload["request_id"].as_str().unwrap();
                let _ = b_approve.resolve_ai_feedback(id, FeedbackDecision::Approved, None);
            } else if env.topic == TOPIC_AI_STREAM_DELTA {
                saw_stream_bg.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
    });

    let turn_out = bridge
        .invoke_desktop(
            call_req(
                "ai.send_message",
                json!({
                    "scope": scope,
                    "session_id": session_id,
                    "text": "把 value 改为 42",
                }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(turn_out["status"]["kind"], "completed");
    assert_eq!(
        fs::read_to_string(root.join("config/settings.toml")).unwrap(),
        "value = 42"
    );
    assert!(saw_stream.load(std::sync::atomic::Ordering::SeqCst));

    let reopened = bridge
        .invoke_desktop(
            call_req(
                "ai.session_open",
                json!({ "scope": scope, "session_id": session_id }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(reopened["can_undo"], true);
    let snap_ref = reopened["latest_turn_snapshot_ref"].clone();

    let listed = bridge
        .invoke_desktop(
            call_req("ai.session_list", json!({ "scope": scope })),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(
        listed["sessions"][0]["last_user_preview"],
        "把 value 改为 42"
    );

    let forked = bridge
        .invoke_desktop(
            call_req(
                "ai.session_fork",
                json!({
                    "scope": scope,
                    "source_session_id": session_id,
                    "from_seq": 2,
                }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_ne!(forked["session_id"], session_id);
    assert_eq!(forked["events"].as_array().unwrap().len(), 3);

    // Undo turn restores formal file cleanly.
    let undone = bridge
        .invoke_desktop(
            call_req(
                "ai.undo_turn",
                json!({
                    "session_id": session_id, "scope": scope,
                    "turn_id": snap_ref["turn_id"], "instance_id": snap_ref["instance_id"],
                }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(undone["outcome"]["status"], "rolled_back");
    assert_eq!(
        fs::read_to_string(root.join("config/settings.toml")).unwrap(),
        "value = 0"
    );

    // Cancel an in-flight turn via ai.cancel.
    let b_send = bridge.clone();
    let scope_send = scope.clone();
    let sid_send = session_id.clone();
    let inflight = tokio::spawn(async move {
        b_send
            .invoke_desktop(
                call_req(
                    "ai.send_message",
                    json!({
                        "scope": scope_send,
                        "session_id": sid_send,
                        "text": "慢速流测试",
                    }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    while bridge.active_session_count() == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let cancel_res = bridge
        .invoke_desktop(
            call_req("ai.cancel", json!({ "session_id": session_id })),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(cancel_res["cancelled"], true);
    let cancelled_turn = inflight.await.unwrap();
    assert_eq!(cancelled_turn["status"]["kind"], "cancelled");
    assert_eq!(bridge.active_session_count(), 0);

    // Crash recovery on session_open: dangling ToolCall is synthesized as INTERRUPTED.
    {
        let mut s = bridge
            .workbench()
            .open_session(
                &SessionScope::Instance {
                    instance_id: INSTANCE.into(),
                },
                &session_id,
            )
            .unwrap();
        s.diary
            .append(&DiaryEvent::ToolCall {
                turn_id: "turn_crash".into(),
                call_id: "dangling_1".into(),
                call_index: 0,
                tool_name: "instance.list".into(),
                arguments: json!({}),
                created_at: 1,
            })
            .unwrap();
    }
    let recovered = bridge
        .invoke_desktop(
            call_req(
                "ai.session_open",
                json!({ "scope": scope, "session_id": session_id }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let recovered_events: Vec<DiaryEvent> =
        serde_json::from_value(recovered["events"].clone()).unwrap();
    assert!(recovered_events.iter().any(|ev| matches!(
        ev,
        DiaryEvent::ToolResult {
            call_id,
            status: ToolResultStatus::Interrupted,
            synthetic: true,
            ..
        } if call_id == "dangling_1"
    )));

    event_worker.abort();
    srv.abort();
}
