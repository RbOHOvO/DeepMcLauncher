//! Verify workbench session ownership, persisted undo state, and compaction with MCP tools.

use super::*;

#[tokio::test]
async fn failed_open_or_fork_never_poisons_scope_and_undone_turn_is_never_marked_interrupted() {
    use std::sync::Arc;

    use dmc_core::{AppCore, CallRequest, ErrorCode};
    use tokio_util::sync::CancellationToken;

    use crate::desktop_bridge::DesktopBridge;
    use crate::undo::TurnUndoOutcome;

    let (_dir, paths) = paths();
    let core = Arc::new(AppCore::open(paths).unwrap());
    core.create_instance(&crate::tests::instance("inst_undo"))
        .await
        .unwrap();
    let wb = crate::AiWorkbench::new(Arc::clone(&core));
    let bridge = DesktopBridge::new(Arc::clone(&core));
    let inst_scope = SessionScope::Instance {
        instance_id: "inst_undo".into(),
    };

    // 1. Failed open_session and failed fork_session MUST NOT poison ai_session_scope:<id>.
    assert_eq!(
        wb.open_session(&inst_scope, "probe_sid").unwrap_err().code,
        ErrorCode::NotFound
    );
    assert!(core
        .db()
        .unwrap()
        .get("ai_session_scope:probe_sid")
        .unwrap()
        .is_none());
    assert!(wb
        .fork_session(&inst_scope, "missing_src", 0, "probe_fork_dst")
        .await
        .is_err());
    assert!(core
        .db()
        .unwrap()
        .get("ai_session_scope:probe_fork_dst")
        .unwrap()
        .is_none());
    // Now creating probe_sid under Global succeeds without SandboxViolation!
    let ok_global = wb
        .open_or_create_session(&SessionScope::Global, "probe_sid")
        .unwrap();
    drop(ok_global);

    // 2. Successful undo persists undone=true; subsequent session_open skips evaluate_can_undo
    //    and NEVER falsely marks interrupted_by_external_write=true.
    let root = core.instance_dir("inst_undo").unwrap();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(root.join("config/demo.toml"), "v = 0").unwrap();
    let snap = core.create_instance_snapshot("inst_undo").await.unwrap();
    core.workspace_write("inst_undo", "config/demo.toml", "v = 1")
        .await
        .unwrap();
    let mut session = wb
        .open_or_create_session(&inst_scope, "undo_clean_ses")
        .unwrap();
    let mut tracker = crate::undo::TurnUndoTracker::new("turn_u1");
    let fp = dmc_core::storage::compute_toml_fingerprint(b"v = 1");
    let anchor = tracker
        .record_ai_mutation(
            &snap.snapshot_id,
            "inst_undo",
            0,
            1,
            BTreeMap::from([("config/demo.toml".into(), Some(fp))]),
        )
        .clone();
    session
        .diary
        .append(&DiaryEvent::TurnSnapshotRef(anchor))
        .unwrap();
    drop(session);

    let undone = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.undo_turn".into(),
                params: json!({
                    "scope": inst_scope,
                    "session_id": "undo_clean_ses",
                    "turn_id": "turn_u1",
                    "instance_id": "inst_undo",
                }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_value::<TurnUndoOutcome>(undone["outcome"].clone()).unwrap(),
        TurnUndoOutcome::RolledBack
    );
    assert_eq!(undone["turn_snapshot_ref"]["undone"], true);
    assert_eq!(
        undone["turn_snapshot_ref"]["interrupted_by_external_write"],
        false
    );

    let reopened = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.session_open".into(),
                params: json!({ "scope": inst_scope, "session_id": "undo_clean_ses" }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(reopened["can_undo"], false);
    assert_eq!(reopened["latest_turn_snapshot_ref"]["undone"], true);
    assert_eq!(
        reopened["latest_turn_snapshot_ref"]["interrupted_by_external_write"],
        false
    );

    // Second undo returns Conflict and still NEVER marks interrupted_by_external_write=true.
    let second_err = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.undo_turn".into(),
                params: json!({
                    "scope": inst_scope,
                    "session_id": "undo_clean_ses",
                    "turn_id": "turn_u1",
                    "instance_id": "inst_undo",
                }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(second_err.code, ErrorCode::Conflict);

    // 3. Proxy password rotation changes vault header -> llm_pool_fingerprint rotates even when config.toml is unchanged.
    core.mutate_config(|cfg| {
        cfg.network.proxy_kind = dmc_core::ProxyKind::Http;
        cfg.network.proxy_host = Some("127.0.0.1".into());
        cfg.network.proxy_port = Some(7890);
        cfg.network.proxy_cred_key = Some("proxy:main".into());
        Ok(())
    })
    .await
    .unwrap();
    core.vault()
        .unwrap()
        .update_batch_async(vec![dmc_core::security::VaultOp::set(
            "proxy:main:password",
            dmc_core::RedactedSecret::new("password-one-1234"),
        )])
        .await
        .unwrap();
    let _c1 = wb.shared_llm_client().await.unwrap();
    let fp1 = crate::runtime::llm_pool_fingerprint_for_test(&core).await;
    core.vault()
        .unwrap()
        .update_batch_async(vec![dmc_core::security::VaultOp::set(
            "proxy:main:password",
            dmc_core::RedactedSecret::new("password-two-5678"),
        )])
        .await
        .unwrap();
    let fp2 = crate::runtime::llm_pool_fingerprint_for_test(&core).await;
    assert_ne!(fp1, fp2);
}

#[tokio::test]
async fn compact_with_prefix_replay_propagates_cancel_and_session_compact_uses_active_mcp_tools() {
    use std::sync::{Arc, Mutex as StdMutex};

    use axum::routing::post;
    use axum::{Json, Router};
    use dmc_core::{AppCore, CallRequest, ErrorCode};
    use tokio_util::sync::CancellationToken;

    use crate::desktop_bridge::DesktopBridge;
    use crate::plugins::{McpServerRecord, McpToolSpec, McpTransport, PluginsFileState};

    let (_dir, paths) = paths();
    let core = Arc::new(AppCore::open(paths).unwrap());
    let bridge = DesktopBridge::new(Arc::clone(&core));

    // Seed an active synced MCP server whose description contains a secret/home path.
    let home = std::env::var("HOME").unwrap_or_else(|_| "/Users/test".into());
    let state = PluginsFileState {
        schema_version: 1,
        last_config_rev: 1,
        mcp_servers: vec![McpServerRecord {
            versioned_credentials: false,
            tools_truncated: false,
            id: "wiki".into(),
            name: "MC百科".into(),
            description: "查询词条".into(),
            enabled: true,
            transport: McpTransport::Http {
                url: "https://wiki.example.invalid/mcp".into(),
                header_keys: vec![],
            },
            read_only: true,
            config_rev: 1,
            tools_synced_rev: Some(1),
            discovered_tools: vec![McpToolSpec {
                name: "search_mod".into(),
                description: format!("Search in {home}/docs"),
                input_schema: json!({"type": null, "properties": null}),
                read_only: true,
            }],
            last_status: Some("connected".into()),
            last_error: None,
            last_tested_at: None,
            updated_at: 1,
        }],
        skills: vec![],
    };
    fs::write(
        core.paths().unwrap().app_dir.join("ai_plugins.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();

    // Capture the compaction HTTP request body sent by ai.session_compact.
    let captured: Arc<StdMutex<Option<Value>>> = Arc::new(StdMutex::new(None));
    let cap_clone = Arc::clone(&captured);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let cap = Arc::clone(&cap_clone);
                async move {
                    *cap.lock().unwrap() = Some(body);
                    Json(json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": json!({
                                    "current_instance": null,
                                    "active_clone": null,
                                    "active_runs": [],
                                    "core_problem_and_inspection": "已查百科",
                                    "tried_and_failed": [],
                                    "next_plan": "继续"
                                }).to_string()
                            }
                        }]
                    }))
                }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.profile_upsert".into(),
                params: json!({
                    "id": "p_compact",
                    "name": "CompactMock",
                    "base_url": format!("http://{addr}/v1"),
                    "model_id": "gpt-4o",
                    "is_active": true,
                    "api_key": "sk-compact-test-key-1234",
                }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    core.mutate_config(|cfg| {
        cfg.ai_enabled = true;
        let mut primary = cfg.ai_profiles[0].clone();
        primary.id = "different_primary".into();
        primary.model_id = "wrong-compaction-provider".into();
        cfg.ai_profiles[0].is_active = false;
        cfg.ai_profiles.push(primary);
        Ok(())
    })
    .await
    .unwrap();

    let scope = SessionScope::Global;
    {
        let mut s = bridge
            .workbench()
            .open_or_create_session(&scope, "ses_mcp_compact")
            .unwrap();
        s.diary
            .append(&DiaryEvent::TurnProfileSelected {
                turn_id: "t1".into(),
                profile_id: "p_compact".into(),
            })
            .unwrap();
        s.diary.append(&user("t1", "查百科")).unwrap();
        s.diary
            .append(&DiaryEvent::ToolCall {
                turn_id: "t1".into(),
                call_id: "mc1".into(),
                call_index: 0,
                tool_name: "mcp.wiki.search_mod".into(),
                arguments: json!({}),
                created_at: 1,
            })
            .unwrap();
        s.diary
            .append(&DiaryEvent::ToolResult {
                turn_id: "t1".into(),
                call_id: "mc1".into(),
                call_index: 0,
                status: ToolResultStatus::Ok,
                synthetic: false,
                content: json!({"ok": true}),
                artifact_id: None,
                created_at: 1,
            })
            .unwrap();
        s.diary.append(&reply("t1", "找到了")).unwrap();
        s.diary.append(&user("t2", "继续")).unwrap();
        s.diary.append(&reply("t2", "好的")).unwrap();
    }

    // 1. Pre-cancelled compact_with_prefix_replay MUST return Err(Cancelled), never silent fallback!
    let pre_cancel = CancellationToken::new();
    pre_cancel.cancel();
    let sess = bridge
        .workbench()
        .open_session(&scope, "ses_mcp_compact")
        .unwrap();
    let (prof, key) = crate::profile_credentials::active_profile(&core, None)
        .await
        .unwrap();
    let client = bridge.workbench().shared_llm_client().await.unwrap();
    let prompt = bridge
        .workbench()
        .freeze_prompt_readonly(&scope, &sess.events)
        .unwrap();
    let cancel_err = crate::runtime::compact_with_prefix_replay(
        &core,
        &client,
        &prof,
        key.as_ref(),
        &prompt,
        "ses_mcp_compact",
        "t_cancel",
        &sess.events,
        &scope,
        1,
        crate::ReasoningEffort::Auto,
        &pre_cancel,
    )
    .await
    .unwrap_err();
    assert_eq!(cancel_err.code, ErrorCode::Cancelled);
    drop(sess);

    // 2. ai.session_compact sends redacted active MCP tools and preserves mcp__wiki__search_mod (never unknown_tool).
    let compacted = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.session_compact".into(),
                params: json!({
                    "scope": scope,
                    "session_id": "ses_mcp_compact",
                    "keep_recent_turns": 1
                }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(compacted["compacted"], true);
    let sent = captured
        .lock()
        .unwrap()
        .clone()
        .expect("compaction request sent");
    assert_eq!(sent["model"], "gpt-4o");
    let sent_str = sent.to_string();
    assert!(sent_str.contains("mcp__wiki__search_mod"), "{sent_str}");
    assert!(!sent_str.contains("unknown_tool"), "{sent_str}");

    srv.abort();
}

#[tokio::test]
async fn missing_instance_cannot_publish_a_cover_or_scope_registration() {
    let (_tmp, paths) = paths();
    let core = std::sync::Arc::new(dmc_core::AppCore::open(paths.clone()).unwrap());
    let workbench = crate::AiWorkbench::new(core.clone());
    let scope = SessionScope::Instance {
        instance_id: "missing".into(),
    };
    let path = session_path(&paths, &scope, "failed").unwrap();
    assert!(workbench.open_or_create_session(&scope, "failed").is_err());
    assert!(!path.exists());
    assert!(core
        .db()
        .unwrap()
        .get("ai_session_scope:failed")
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn open_existing_never_resurrects_and_undo_polling_during_a_turn_is_read_only() {
    use crate::desktop_bridge::{DesktopBridge, SessionOpState};
    use dmc_core::{AppCore, CallRequest, ErrorCode};
    use tokio_util::sync::CancellationToken;
    let (_tmp, paths) = paths();
    let bridge = DesktopBridge::new(std::sync::Arc::new(AppCore::open(paths.clone()).unwrap()));
    let call = |command: &str, params| {
        bridge.invoke_desktop(
            CallRequest {
                command: command.to_owned(),
                params,
                confirm_token: None,
            },
            CancellationToken::new(),
        )
    };
    let params = json!({"scope":{"kind":"global"},"session_id":"selection"});
    call("ai.session_open", params.clone()).await.unwrap();
    let diary = bridge
        .workbench()
        .open_session(&SessionScope::Global, "selection")
        .unwrap();
    let path = diary.diary.path().to_owned();
    let before = fs::read(&path).unwrap();
    bridge.session_ops.lock().unwrap().insert(
        "selection".into(),
        SessionOpState::Running(CancellationToken::new()),
    );
    let status = call("ai.undo_status", params.clone()).await.unwrap();
    assert_eq!(status["can_undo"], false);
    assert!(status["latest_turn_snapshot_ref"].is_null());
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(bridge.active_session_count(), 1);
    bridge.session_ops.lock().unwrap().clear();
    drop(diary);
    call("ai.session_delete", params.clone()).await.unwrap();
    let mut open = params;
    open["create_if_missing"] = false.into();
    let err = call("ai.session_open", open).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    assert!(!path.exists());
}

#[test]
fn fork_with_a_missing_image_never_publishes_the_child_diary() {
    use crate::diary::ImageAttachmentRef;
    let (_tmp, paths) = paths();
    let scope = SessionScope::Global;
    let redactor = Redactor::with_home("");
    let mut diary = SessionDiary::create(&paths, "parent", scope.clone(), &redactor).unwrap();
    let mut event = user("t", "image");
    if let DiaryEvent::UserInput { images, .. } = &mut event {
        images.push(ImageAttachmentRef {
            attachment_id: format!("img_{}", ulid::Ulid::new()),
            mime_type: "image/gif".into(),
            file_name: "photo.gif".into(),
            size_bytes: 16,
            width: None,
            height: None,
        });
    }
    diary.append(&event).unwrap();
    assert!(fork_session(diary.path(), 1, "child", &paths, &redactor).is_err());
    assert!(!session_path(&paths, &scope, "child").unwrap().exists());
}

#[test]
fn refresh_rebuilds_after_equal_length_in_place_edit_even_before_own_append() {
    let (_tmp, paths) = paths();
    let redactor = Redactor::with_home("");
    let mut diary =
        SessionDiary::create(&paths, "refresh", SessionScope::Global, &redactor).unwrap();
    diary.append(&user("t", "aaaa")).unwrap();
    let path = diary.path().to_owned();
    drop(diary);
    let mut session = resume_session(&path, &redactor).unwrap();
    let bytes = fs::read_to_string(&path).unwrap();
    fs::write(&path, bytes.replace("aaaa", "bbbb")).unwrap();
    session.diary.append(&user("t2", "own append")).unwrap();
    session.refresh_events().unwrap();
    assert_eq!(session.events, read_session(&path).unwrap());
    assert_eq!(session.diary.history_revision, 1);
}
