//! 桌面桥接的离线凭据、权威撤回、产物隔离和请求取消回归。

use std::fs;

use dmc_core::commands::L3Decision;
use dmc_core::mc::InstanceSubdirKind;
use dmc_core::storage::compute_toml_fingerprint;
use dmc_core::{DmcResult, RedactedSecret};

use super::*;
use dmc_ai::diary::{DiaryEvent, ToolResultStatus};
use dmc_ai::undo::TurnSnapshotRefRecord;

async fn invoke(bridge: &DesktopBridge, command: &str, params: Value) -> DmcResult<Value> {
    bridge
        .invoke_desktop(call_req(command, params), CancellationToken::new())
        .await
}

fn model(base_url: &str, key: Option<&str>) -> Value {
    json!({
        "id": "profile_a", "name": "Test", "model_id": "test",
        "base_url": base_url, "api_key": key, "is_active": true,
    })
}

#[test]
fn decisions_are_importable_at_public_paths_and_roundtrip_serde() {
    fn roundtrip<
        T: serde::Serialize + serde::de::DeserializeOwned + std::fmt::Debug + PartialEq,
    >(
        value: T,
    ) {
        assert_eq!(
            serde_json::from_value::<T>(serde_json::to_value(&value).unwrap()).unwrap(),
            value
        );
    }
    roundtrip(dmc_ai::FeedbackDecision::Approved);
    roundtrip(L3Decision::Approved);
}

#[tokio::test]
async fn credentials_are_origin_bound_for_probes_upserts_and_runtime() {
    let f = Fixture::new();
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let origin_a = "https://PROVIDER-A.example:443/v1";
    let origin_b = "https://provider-b.example/v1";

    let saved = invoke(
        &bridge,
        "ai.profile_upsert",
        model(origin_a, Some("sk-secret-A")),
    )
    .await
    .unwrap();
    assert_eq!(saved["has_api_key"], true);
    let key_a = f.core.config_snapshot().await.ai_profiles[0]
        .cred_key
        .clone();
    assert!(key_a.starts_with("ai_profile:profile_a:"));
    let same = invoke(
        &bridge,
        "ai.profile_upsert",
        model("https://provider-a.example/models", None),
    )
    .await
    .unwrap();
    assert_eq!(same["has_api_key"], true);
    assert_eq!(
        f.core.config_snapshot().await.ai_profiles[0].cred_key,
        key_a
    );

    let probe_error = invoke(
        &bridge,
        "ai.profile_test",
        json!({"id": "profile_a", "base_url": origin_b}),
    )
    .await
    .unwrap_err();
    assert_eq!(probe_error.code, ErrorCode::InvalidParams);
    assert!(!probe_error.message.contains("sk-secret-A"));

    // 绕开档案编辑命令修改配置，运行时仍独立拒绝发送密钥。
    f.core
        .mutate_config(|cfg| {
            cfg.ai_enabled = true;
            cfg.ai_profiles[0].base_url = origin_b.into();
            Ok(())
        })
        .await
        .unwrap();
    let runtime_error = invoke(
        &bridge,
        "ai.send_message",
        json!({
            "scope": {"kind": "global"}, "session_id": "wrong_origin", "text": "ping",
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(runtime_error.code, ErrorCode::InvalidParams);
    assert!(runtime_error.message.contains("服务源"));
    assert_eq!(
        invoke(&bridge, "ai.profile_list", json!({})).await.unwrap()["profiles"][0]["has_api_key"],
        false
    );
    f.core
        .mutate_config(|cfg| {
            cfg.ai_profiles[0].base_url = origin_a.into();
            Ok(())
        })
        .await
        .unwrap();

    let cleared = invoke(&bridge, "ai.profile_upsert", model(origin_b, None))
        .await
        .unwrap();
    assert_eq!(cleared["has_api_key"], false);
    assert!(f.core.config_snapshot().await.ai_profiles[0]
        .cred_key
        .is_empty());
    assert!(f.core.vault().unwrap().get(&key_a).unwrap().is_none());
}

#[tokio::test]
async fn rotation_and_mirror_commits_preserve_both_changes_and_ignore_orphaned_keys() {
    let f = Fixture::new();
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let url = "https://provider.example/v1";
    invoke(
        &bridge,
        "ai.profile_upsert",
        model(url, Some("first-profile-secret")),
    )
    .await
    .unwrap();
    let old_key = f.core.config_snapshot().await.ai_profiles[0]
        .cred_key
        .clone();
    let (update, mirror) = tokio::join!(
        invoke(
            &bridge,
            "ai.profile_upsert",
            model(url, Some("second-profile-secret"))
        ),
        f.core.set_mirror_enabled("bmclapi", false),
    );
    assert_eq!(update.unwrap()["has_api_key"], true);
    mirror.unwrap();
    let cfg = f.core.config_snapshot().await;
    assert!(!cfg.mirrors.bmclapi.enabled);
    let new_key = &cfg.ai_profiles[0].cred_key;
    assert_ne!(&old_key, new_key);
    let vault = f.core.vault().unwrap();
    assert!(vault.get(&old_key).unwrap().is_none());
    assert!(vault.get(new_key).unwrap().is_some());

    let mut orphan = model(url, Some("legacy-orphan-secret"));
    orphan["id"] = json!("orphan");
    orphan["is_active"] = json!(false);
    invoke(&bridge, "ai.profile_upsert", orphan).await.unwrap();
    let orphaned_key = f
        .core
        .config_snapshot()
        .await
        .ai_profiles
        .iter()
        .find(|profile| profile.id == "orphan")
        .unwrap()
        .cred_key
        .clone();
    f.core
        .mutate_config(|cfg| {
            cfg.ai_profiles.retain(|profile| profile.id != "orphan");
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        invoke(&bridge, "ai.profile_delete", json!({"id": "profile_a"}))
            .await
            .unwrap()["deleted"],
        true
    );
    assert!(vault.get(new_key).unwrap().is_none());
    let recreated = invoke(&bridge, "ai.profile_upsert", model(url, None))
        .await
        .unwrap();
    assert_eq!(recreated["has_api_key"], false);
    assert!(vault.get(&orphaned_key).unwrap().is_some());
}

#[tokio::test]
async fn session_open_persists_external_write_interruption_after_file_revert() {
    let f = Fixture::new();
    let root = f.instance(INSTANCE).await;
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let scope = SessionScope::Instance {
        instance_id: INSTANCE.into(),
    };
    let mut session = bridge
        .workbench()
        .open_or_create_session(&scope, "undo_authority")
        .unwrap();
    let snapshot = f.core.create_instance_snapshot(INSTANCE).await.unwrap();
    let target = "config/settings.toml";
    f.core
        .workspace_write(INSTANCE, target, "value = 1")
        .await
        .unwrap();
    let anchor = TurnSnapshotRefRecord {
        turn_id: "turn_real".into(),
        snapshot_id: snapshot.snapshot_id,
        instance_id: INSTANCE.into(),
        base_rev: 0,
        last_rev: 1,
        interrupted_by_external_write: false,
        undone: false,
        target_fingerprints: [(target.into(), Some(compute_toml_fingerprint(b"value = 1")))].into(),
    };
    session
        .diary
        .append(&DiaryEvent::TurnSnapshotRef(anchor))
        .unwrap();
    drop(session);

    let params = |turn_id: &str, instance_id: &str| {
        json!({
            "scope": scope, "session_id": "undo_authority", "turn_id": turn_id, "instance_id": instance_id,
        })
    };
    for invalid in [
        params("turn_forged", INSTANCE),
        params("turn_real", "other"),
    ] {
        assert_eq!(
            invoke(&bridge, "ai.undo_turn", invalid)
                .await
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
    }
    let mut forged = params("turn_real", INSTANCE);
    forged["snapshot_id"] = json!("forged_snapshot");
    assert_eq!(
        invoke(&bridge, "ai.undo_turn", forged)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );

    let open = json!({"scope": scope, "session_id": "undo_authority"});
    assert_eq!(
        invoke(&bridge, "ai.session_open", open.clone())
            .await
            .unwrap()["can_undo"],
        true
    );
    let db = f.core.db().unwrap();
    db.insert_run_starting("undo_busy", INSTANCE, None).unwrap();
    let busy = invoke(&bridge, "ai.session_open", open.clone())
        .await
        .unwrap();
    assert_eq!(busy["can_undo"], false);
    assert_eq!(
        busy["latest_turn_snapshot_ref"]["interrupted_by_external_write"],
        false
    );
    db.mark_run_exited("undo_busy").unwrap();
    assert_eq!(
        invoke(&bridge, "ai.session_open", open.clone())
            .await
            .unwrap()["can_undo"],
        true
    );

    fs::write(root.join(target), "player edit").unwrap();
    assert_eq!(
        invoke(&bridge, "ai.session_open", open.clone())
            .await
            .unwrap()["can_undo"],
        false
    );
    // Revert the bytes before any undo request. The open operation alone must persist the interruption.
    fs::write(root.join(target), "value = 1").unwrap();
    let reopened = invoke(&bridge, "ai.session_open", open).await.unwrap();
    assert_eq!(reopened["can_undo"], false);
    assert_eq!(
        reopened["latest_turn_snapshot_ref"]["interrupted_by_external_write"],
        true
    );
    assert_eq!(
        reopened["events"].as_array().unwrap().last().unwrap()["interrupted_by_external_write"],
        true
    );
    let undone = invoke(&bridge, "ai.undo_turn", params("turn_real", INSTANCE))
        .await
        .unwrap();
    assert_eq!(undone["outcome"]["status"], "interrupted_by_external_write");
    assert_eq!(fs::read_to_string(root.join(target)).unwrap(), "value = 1");
}

#[tokio::test]
async fn artifact_read_is_session_bound_and_forks_copy_only_the_prefix() {
    let f = Fixture::new();
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let scope = SessionScope::Global;
    let mut parent = bridge
        .workbench()
        .open_or_create_session(&scope, "artifact_parent")
        .unwrap();
    let other = bridge
        .workbench()
        .open_or_create_session(&scope, "artifact_other")
        .unwrap();
    let a = f
        .core
        .write_redacted_artifact("artifact_parent", "artifact A")
        .await
        .unwrap();
    let b = f
        .core
        .write_redacted_artifact("artifact_parent", "artifact B")
        .await
        .unwrap();
    let c = f
        .core
        .write_redacted_artifact("artifact_other", "artifact C")
        .await
        .unwrap();
    for (index, artifact) in [&a, &b].into_iter().enumerate() {
        let call_id = format!("call_{index}");
        parent
            .diary
            .append(&DiaryEvent::ToolCall {
                turn_id: "turn".into(),
                call_id: call_id.clone(),
                call_index: index,
                tool_name: "mod.list".into(),
                arguments: json!({}),
                created_at: 1,
            })
            .unwrap();
        assert_eq!(
            parent
                .diary
                .append(&DiaryEvent::ToolResult {
                    turn_id: "turn".into(),
                    call_id,
                    call_index: index,
                    content: json!({"artifact_id": artifact.artifact_id}),
                    status: ToolResultStatus::Ok,
                    synthetic: false,
                    artifact_id: Some(artifact.artifact_id.clone()),
                    created_at: 1,
                })
                .unwrap(),
            if index == 0 { 3 } else { 5 }
        );
    }
    drop(parent);
    drop(other);
    let read = |id: &str| {
        call_req(
            "artifact.read",
            json!({"artifact_id": id, "offset_line": 0, "limit_lines": 1}),
        )
    };
    let cancel = CancellationToken::new();
    let own = bridge
        .invoke_desktop_for_session(read(&a.artifact_id), "artifact_parent", cancel.clone())
        .await
        .unwrap();
    assert_eq!(own["lines"][0], "artifact A");
    for sid in ["artifact_other", "nonexistent"] {
        assert_eq!(
            bridge
                .invoke_desktop_for_session(read(&a.artifact_id), sid, cancel.clone())
                .await
                .unwrap_err()
                .code,
            ErrorCode::SandboxViolation
        );
    }
    let fork = json!({
        "scope": scope, "source_session_id": "artifact_parent",
        "from_seq": 3, "new_session_id": "artifact_child",
    });
    let paths = f.core.paths().unwrap();
    let artifacts = paths.data_root.join("cache/artifacts");
    let a_filename = format!("{}.txt", a.artifact_id);
    let source_artifact = artifacts.join("artifact_parent").join(&a_filename);
    // Evicted/missing cache artifacts are skipped gracefully instead of failing fork_session.
    let moved = source_artifact.with_extension("held");
    fs::rename(&source_artifact, &moved).unwrap();
    let evicted_fork = json!({
        "scope": scope, "source_session_id": "artifact_parent",
        "from_seq": 3, "new_session_id": "artifact_child_evicted",
    });
    invoke(&bridge, "ai.session_fork", evicted_fork)
        .await
        .unwrap();
    assert!(
        dmc_ai::diary::session_path(paths, &scope, "artifact_child_evicted")
            .unwrap()
            .exists()
    );
    fs::rename(moved, source_artifact).unwrap();

    invoke(&bridge, "ai.session_fork", fork.clone())
        .await
        .unwrap();
    // A legacy or partially copied child may need its prefix artifacts restored on retry.
    fs::remove_file(artifacts.join("artifact_child").join(a_filename)).unwrap();
    invoke(&bridge, "ai.session_fork", fork).await.unwrap();

    let inherited = bridge
        .invoke_desktop_for_session(read(&a.artifact_id), "artifact_child", cancel.clone())
        .await
        .unwrap();
    assert_eq!(inherited["lines"][0], "artifact A");
    for artifact in [b, c] {
        let error = bridge
            .invoke_desktop_for_session(
                read(&artifact.artifact_id),
                "artifact_child",
                cancel.clone(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::SandboxViolation);
    }
}

#[tokio::test]
async fn host_path_resolution_returns_the_native_folder() {
    let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let f = Fixture {
        core: Arc::new(dmc_core::AppCore::open(Fixture::paths(&temp)).unwrap()),
        _temp: temp,
    };
    let root = f.instance(INSTANCE).await;
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    assert_eq!(
        bridge
            .resolve_instance_subdir_host(INSTANCE, InstanceSubdirKind::Root)
            .unwrap(),
        root.canonicalize().unwrap()
    );
}

#[tokio::test]
async fn request_id_cancels_pending_command_and_releases_registration() {
    let f = Fixture::new();
    f.instance(INSTANCE).await;
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let mut events = f.core.events().subscribe();
    let mut request = Box::pin(bridge.invoke_desktop_with_id(
        Some("req_1".to_owned()),
        call_req("instance.delete", json!({"instance_id": INSTANCE})),
    ));
    tokio::select! {
        _ = &mut request => panic!("命令在确认前结账"),
        received = events.recv() => assert_eq!(received.unwrap().topic, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED),
    }
    assert!(bridge.cancel_request("req_1"));
    let response = request.await;
    assert_eq!(response.error.unwrap().code, ErrorCode::Cancelled);
    assert!(!bridge.cancel_request("req_1"));
    assert!(bridge.pending_l3_approvals().is_empty());
    assert!(f.core.load_instance(INSTANCE).is_ok());
}

#[cfg(unix)]
#[tokio::test]
async fn credential_delete_queue_persists_and_drains_on_bridge_restart() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    invoke(
        &bridge,
        "ai.profile_upsert",
        model("https://provider.example", Some("test-profile-secret")),
    )
    .await
    .unwrap();
    let cfg = f.core.config_snapshot().await;
    let key = cfg.ai_profiles[0].cred_key.clone();
    let origin_key = format!("{key}:origin");
    let lock_file = f.core.paths().unwrap().app_dir.join(".credentials.lock");
    fs::set_permissions(&lock_file, fs::Permissions::from_mode(0o644)).unwrap();
    let error = invoke(&bridge, "ai.profile_delete", json!({"id": "profile_a"}))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::CredentialsInsecurePermissions);
    assert!(f.core.config_snapshot().await.ai_profiles.is_empty());

    let queue = "ai:pending_vault_deletes";
    let queued = f.core.db().unwrap().get(queue).unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&queued).unwrap(),
        json!([key, origin_key])
    );
    fs::set_permissions(&lock_file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(f.core.vault().unwrap().get(&key).unwrap().is_some());
    assert!(f.core.vault().unwrap().get(&origin_key).unwrap().is_some());

    drop(bridge);
    let Fixture { _temp: temp, core } = f;
    drop(core);
    let core = Arc::new(dmc_core::AppCore::open(Fixture::paths(&temp)).unwrap());
    let _restarted = DesktopBridge::new(Arc::clone(&core));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while core.db().unwrap().get(queue).unwrap().is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(core.vault().unwrap().get(&key).unwrap().is_none());
    assert!(core.vault().unwrap().get(&origin_key).unwrap().is_none());
}

#[tokio::test]
async fn raw_byok_is_redacted_at_startup_and_edited_config_cannot_rebind_it() {
    use dmc_core::security::RedactionExit;

    let f = Fixture::new();
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let raw = "byok-custom-secret-no-prefix-999";
    let origin_a = "https://provider-a.example";
    let origin_b = "https://provider-b.example";
    invoke(
        &bridge,
        "ai.profile_upsert",
        model(&format!("{origin_a}/v1"), Some(raw)),
    )
    .await
    .unwrap();
    f.core
        .mutate_config(|cfg| {
            cfg.ai_enabled = true;
            Ok(())
        })
        .await
        .unwrap();
    let key = f.core.config_snapshot().await.ai_profiles[0]
        .cred_key
        .clone();
    let config = f.core.paths().unwrap().app_dir.join("config.toml");
    drop(bridge);
    let Fixture { _temp: temp, core } = f;
    drop(core);
    let original = fs::read_to_string(&config).unwrap();
    assert!(original.contains(origin_a));
    fs::write(&config, original.replace(origin_a, origin_b)).unwrap();
    let core = Arc::new(dmc_core::AppCore::open(Fixture::paths(&temp)).unwrap());

    let redacted = core.redactor().redact_for_exit(
        RedactionExit::CrashExport,
        &format!("leak {raw} {origin_a}"),
    );
    assert!(redacted.contains("<REDACTED:"));
    assert!(!redacted.contains(raw));
    assert!(redacted.contains(origin_a));
    assert_eq!(core.config_snapshot().await.ai_profiles[0].cred_key, key);
    let vault = core.vault().unwrap();
    assert_eq!(vault.get(&key).unwrap().unwrap().expose_secret(), raw);
    assert_eq!(
        vault
            .get(&format!("{key}:origin"))
            .unwrap()
            .unwrap()
            .expose_secret(),
        "https://provider-a.example:443"
    );

    let bridge = DesktopBridge::new(core);
    assert_profile_rejected(&bridge, "wrong_origin_config").await;
}

#[tokio::test]
async fn unbound_legacy_vault_key_cannot_be_sent_or_reused() {
    let f = Fixture::new();
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let url = "https://provider-a.example/v1";
    let key = "ai_profile:unbound_legacy";
    invoke(&bridge, "ai.profile_upsert", model(url, None))
        .await
        .unwrap();
    // Intentional legacy fixture: the vault entry has no companion binding.
    f.core
        .vault()
        .unwrap()
        .set(key, RedactedSecret::new("legacy-byok-secret"))
        .unwrap();
    f.core
        .mutate_config(|cfg| {
            cfg.ai_enabled = true;
            cfg.ai_profiles[0].cred_key = key.into();
            Ok(())
        })
        .await
        .unwrap();
    assert_profile_rejected(&bridge, "unbound_legacy").await;
    let updated = invoke(&bridge, "ai.profile_upsert", model(url, None))
        .await
        .unwrap();
    assert_eq!(updated["has_api_key"], false);
    assert!(f.core.config_snapshot().await.ai_profiles[0]
        .cred_key
        .is_empty());
}

async fn assert_profile_rejected(bridge: &DesktopBridge, session: &str) {
    for (command, args) in [
        ("ai.profile_test", json!({"id": "profile_a"})),
        (
            "ai.send_message",
            json!({"scope": {"kind": "global"}, "session_id": session, "text": "ping"}),
        ),
    ] {
        let error = invoke(bridge, command, args).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams);
        assert!(error.message.contains("重新填写 API Key"));
    }
}

#[tokio::test]
async fn fork_retry_rejects_a_header_only_child_before_replaying_history() {
    use dmc_ai::diary::{session_path, ForkOrigin};

    let f = Fixture::new();
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let scope = SessionScope::Global;
    let parent = bridge
        .workbench()
        .open_or_create_session(&scope, "truncated_parent")
        .unwrap();
    assert!(parent.events.len() > 1);
    drop(parent);
    let target = session_path(f.core.paths().unwrap(), &scope, "truncated_child").unwrap();
    let header = DiaryEvent::SessionMeta {
        session_id: "truncated_child".into(),
        mcp_tools: None,
        scope: scope.clone(),
        forked_from: Some(ForkOrigin {
            session_id: "truncated_parent".into(),
            from_seq: 1,
        }),
        created_at: 1,
    };
    let header_only = format!("{}\n", serde_json::to_string(&header).unwrap());
    fs::write(&target, &header_only).unwrap();
    let params = json!({
        "scope": scope, "source_session_id": "truncated_parent",
        "from_seq": 1, "new_session_id": "truncated_child",
    });
    let err = invoke(&bridge, "ai.session_fork", params.clone())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(fs::read_to_string(&target).unwrap(), header_only);
    fs::remove_file(&target).unwrap();
    let created = invoke(&bridge, "ai.session_fork", params.clone())
        .await
        .unwrap();
    let retried = invoke(&bridge, "ai.session_fork", params).await.unwrap();
    assert_eq!(created["events"], retried["events"]);
    assert_eq!(retried["events"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn session_open_persists_corrupt_instance_interruption_after_toml_restore() {
    let f = Fixture::new();
    let root = f.instance(INSTANCE).await;
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let scope = SessionScope::Instance {
        instance_id: INSTANCE.into(),
    };
    let mut session = bridge
        .workbench()
        .open_or_create_session(&scope, "corrupt_config")
        .unwrap();
    let snapshot = f.core.create_instance_snapshot(INSTANCE).await.unwrap();
    let target = "config/settings.toml";
    let body = "value = 1";
    f.core
        .workspace_write(INSTANCE, target, body)
        .await
        .unwrap();
    session
        .diary
        .append(&DiaryEvent::TurnSnapshotRef(TurnSnapshotRefRecord {
            turn_id: "turn_config".into(),
            snapshot_id: snapshot.snapshot_id,
            instance_id: INSTANCE.into(),
            base_rev: 0,
            last_rev: 1,
            interrupted_by_external_write: false,
            undone: false,
            target_fingerprints: [(
                target.into(),
                Some(compute_toml_fingerprint(body.as_bytes())),
            )]
            .into(),
        }))
        .unwrap();
    drop(session);

    let open = json!({ "scope": scope, "session_id": "corrupt_config" });
    assert_eq!(
        invoke(&bridge, "ai.session_open", open.clone())
            .await
            .unwrap()["can_undo"],
        true
    );
    let config = root.join("instance.toml");
    let original = fs::read(&config).unwrap();
    fs::remove_file(&config).unwrap();
    let missing = invoke(&bridge, "ai.session_open", open.clone())
        .await
        .unwrap();
    assert_eq!(missing["can_undo"], false);
    assert_eq!(
        missing["latest_turn_snapshot_ref"]["interrupted_by_external_write"],
        false
    );
    fs::write(&config, b"[broken").unwrap();
    let corrupt = invoke(&bridge, "ai.session_open", open.clone())
        .await
        .unwrap();
    assert_eq!(corrupt["can_undo"], false);
    assert_eq!(
        corrupt["latest_turn_snapshot_ref"]["interrupted_by_external_write"],
        true
    );

    fs::write(&config, original).unwrap();
    let reopened = invoke(&bridge, "ai.session_open", open).await.unwrap();
    assert_eq!(reopened["can_undo"], false);
    assert_eq!(
        reopened["latest_turn_snapshot_ref"]["interrupted_by_external_write"],
        true
    );
    assert_eq!(
        reopened["events"].as_array().unwrap().last().unwrap()["interrupted_by_external_write"],
        true
    );
}

#[tokio::test]
async fn startup_vault_drain_recovers_both_sides_of_profile_config_commit() {
    const QUEUE: &str = "ai:pending_vault_deletes";
    for commit in [false, true] {
        let f = Fixture::new();
        let bridge = DesktopBridge::new(Arc::clone(&f.core));
        invoke(
            &bridge,
            "ai.profile_upsert",
            model("https://provider.example", Some("test-profile-key")),
        )
        .await
        .unwrap();
        let key = f.core.config_snapshot().await.ai_profiles[0]
            .cred_key
            .clone();
        let origin_key = format!("{key}:origin");
        f.core
            .db()
            .unwrap()
            .set_with_ttl(QUEUE, &json!([key, origin_key]).to_string(), None)
            .unwrap();
        if commit {
            f.core
                .mutate_config(|cfg| {
                    cfg.ai_profiles.clear();
                    Ok(())
                })
                .await
                .unwrap();
        }
        assert!(f.core.vault().unwrap().get(&key).unwrap().is_some());
        assert!(f.core.vault().unwrap().get(&origin_key).unwrap().is_some());
        drop(bridge);
        let Fixture { _temp: temp, core } = f;
        drop(core);

        let core = Arc::new(dmc_core::AppCore::open(Fixture::paths(&temp)).unwrap());
        let _restarted = DesktopBridge::new(Arc::clone(&core));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while core.db().unwrap().get(QUEUE).unwrap().is_some() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(core.vault().unwrap().get(&key).unwrap().is_none(), commit);
        assert_eq!(
            core.vault().unwrap().get(&origin_key).unwrap().is_none(),
            commit
        );
    }
}

#[tokio::test]
async fn session_delete_verifies_scope_preserves_foreign_artifacts_and_defaults_compact_to_four() {
    let f = Fixture::new();
    f.instance(INSTANCE).await;
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let global_scope = SessionScope::Global;
    let inst_scope = SessionScope::Instance {
        instance_id: INSTANCE.into(),
    };

    let mut session = bridge
        .workbench()
        .open_or_create_session(&global_scope, "shared_target")
        .unwrap();
    let art = f
        .core
        .write_redacted_artifact("shared_target", "precious artifact line")
        .await
        .unwrap();
    // Append 5 turns so manual compaction with default keep=4 compacts turn 1 and keeps turns 2..=5.
    for n in 1..=5 {
        let tid = format!("t_{n}");
        session
            .diary
            .append(&DiaryEvent::UserInput {
                turn_id: tid.clone(),
                text: format!("user turn {n}"),
                attached_run_id: None,
                mode: None,
                images: Vec::new(),
                created_at: n,
            })
            .unwrap();
        session
            .diary
            .append(&DiaryEvent::AssistantText {
                finish_reason: None,
                turn_id: tid,
                text: format!("reply {n}"),
                usage: None,
                created_at: n,
            })
            .unwrap();
    }
    drop(session);

    // 1. P2-2: Manual compaction without keep_recent_turns defaults to KEEP_RECENT_USER_TURNS (4).
    let compacted = invoke(
        &bridge,
        "ai.session_compact",
        json!({ "scope": global_scope, "session_id": "shared_target" }),
    )
    .await
    .unwrap();
    assert_eq!(compacted["compacted"], true);
    let reopened = invoke(
        &bridge,
        "ai.session_open",
        json!({ "scope": global_scope, "session_id": "shared_target" }),
    )
    .await
    .unwrap();
    let last_event = reopened["events"].as_array().unwrap().last().unwrap();
    // Events: [0]=meta, [1]=context, [2]=u1, [3]=a1, [4]=u2... -> keeping 4 turns keeps from index 4, so compacted_through_seq == 3!
    assert_eq!(last_event["type"], "compaction");
    assert_eq!(last_event["compacted_through_seq"], 3);

    // 2. P0-11: Deleting with wrong scope MUST reject and leave Global JSONL, DB owner & artifacts intact!
    let wrong_del = invoke(
        &bridge,
        "ai.session_delete",
        json!({ "scope": inst_scope, "session_id": "shared_target" }),
    )
    .await
    .unwrap_err();
    assert_eq!(wrong_del.code, ErrorCode::SandboxViolation);
    let page = bridge
        .invoke_desktop_for_session(
            call_req(
                "artifact.read",
                json!({ "artifact_id": art.artifact_id, "offset_line": 0, "limit_lines": 1 }),
            ),
            "shared_target",
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(page["lines"][0], "precious artifact line");

    // Non-existent session delete returns deleted:false without error.
    let absent = invoke(
        &bridge,
        "ai.session_delete",
        json!({ "scope": inst_scope, "session_id": "never_created" }),
    )
    .await
    .unwrap();
    assert_eq!(absent["deleted"], false);

    // 3. P1-10: While diary writer is held open, session_delete is blocked with InstanceBusy!
    let held = bridge
        .workbench()
        .open_session(&global_scope, "shared_target")
        .unwrap();
    let busy_err = invoke(
        &bridge,
        "ai.session_delete",
        json!({ "scope": global_scope, "session_id": "shared_target" }),
    )
    .await
    .unwrap_err();
    assert_eq!(busy_err.code, ErrorCode::InstanceBusy);
    drop(held);

    // 4. Legitimate delete removes JSONL, owner registration, and session-bound artifacts.
    let ok_del = invoke(
        &bridge,
        "ai.session_delete",
        json!({ "scope": global_scope, "session_id": "shared_target" }),
    )
    .await
    .unwrap();
    assert_eq!(ok_del["deleted"], true);
    assert!(f
        .core
        .read_artifact_page("shared_target", &art.artifact_id, 0, 1)
        .await
        .is_err());

    // 5. P1-R3: session_compact propagates cancel immediately on slow upstream and releases Maintenance guard cleanly.
    let hang_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hang_addr = hang_listener.local_addr().unwrap();
    let hang_srv = tokio::spawn(async move {
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(std::future::pending::<axum::http::StatusCode>),
        );
        let _ = axum::serve(hang_listener, app).await;
    });
    invoke(
        &bridge,
        "ai.profile_upsert",
        model(
            &format!("http://{hang_addr}/v1"),
            Some("sk-compact-cancel-key"),
        ),
    )
    .await
    .unwrap();
    f.core
        .mutate_config(|cfg| {
            cfg.ai_enabled = true;
            Ok(())
        })
        .await
        .unwrap();
    {
        let mut s = bridge
            .workbench()
            .open_or_create_session(&global_scope, "cancel_compact")
            .unwrap();
        for i in 1..=6 {
            s.diary
                .append(&DiaryEvent::UserInput {
                    turn_id: format!("ct{i}"),
                    text: format!("q{i}"),
                    attached_run_id: None,
                    mode: None,
                    images: Vec::new(),
                    created_at: i,
                })
                .unwrap();
            s.diary
                .append(&DiaryEvent::AssistantText {
                    finish_reason: None,
                    turn_id: format!("ct{i}"),
                    text: format!("a{i}"),
                    usage: None,
                    created_at: i,
                })
                .unwrap();
        }
    }
    let compact_cancel = CancellationToken::new();
    let trigger = compact_cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        trigger.cancel();
    });
    let compact_err = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        bridge.invoke_desktop(
            call_req(
                "ai.session_compact",
                json!({ "scope": global_scope, "session_id": "cancel_compact" }),
            ),
            compact_cancel,
        ),
    )
    .await
    .expect("session_compact must cancel promptly without waiting 25s")
    .unwrap_err();
    assert_eq!(compact_err.code, ErrorCode::Cancelled);
    let del_after_cancel = invoke(
        &bridge,
        "ai.session_delete",
        json!({ "scope": global_scope, "session_id": "cancel_compact" }),
    )
    .await
    .unwrap();
    assert_eq!(del_after_cancel["deleted"], true);
    hang_srv.abort();
}
