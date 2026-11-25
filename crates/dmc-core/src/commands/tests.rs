//! 统一调度、确认口令、风险门禁与真实应用入口的离线验证。

use std::sync::Mutex;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::storage::FsPaths;
use crate::ErrorCode;

fn fixture(channel: DispatchChannel) -> (TempDir, CommandDispatcher) {
    let tmp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        tmp.path().join("app"),
        tmp.path().join("data"),
    ))
    .unwrap();
    (tmp, CommandDispatcher::new(core, channel))
}

fn request(command: &str, params: Value) -> CallRequest {
    CallRequest {
        command: command.into(),
        params,
        confirm_token: None,
    }
}

async fn call(dispatcher: &CommandDispatcher, command: &str, params: Value) -> DmcResult<Value> {
    dispatcher
        .dispatch(request(command, params), CancellationToken::new())
        .await
}

fn create_request() -> CallRequest {
    request(
        "instance.create",
        json!({"id": "sample", "name": "Sample", "mc_version": "1.21.1"}),
    )
}

async fn create(dispatcher: &CommandDispatcher) {
    dispatcher
        .dispatch(create_request(), CancellationToken::new())
        .await
        .unwrap();
}

fn hooked_create() -> CallRequest {
    let mut req = create_request();
    req.params["hooks"] = json!({"pre_launch": "echo local", "post_exit": "echo goodbye"});
    req
}

async fn confirmation(dispatcher: &CommandDispatcher, req: CallRequest) -> CallRequest {
    let err = dispatcher
        .dispatch(req.clone(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfirmationRequired);
    let hint = err.hint.unwrap();
    let token = hint
        .split_once("confirm_token=")
        .unwrap()
        .1
        .split('，')
        .next()
        .unwrap();
    assert_eq!(token.len(), 32);
    assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    CallRequest {
        confirm_token: Some(token.into()),
        ..req
    }
}

#[test]
fn schema_bytes_and_canonical_parameter_encoding_are_stable() {
    let all = export_command_schemas(None).unwrap();
    assert!(all.len() >= 65);
    let encoded = serde_json::to_vec(&all).unwrap();
    assert_eq!(
        encoded,
        serde_json::to_vec(&export_command_schemas(None).unwrap()).unwrap()
    );
    for (command, entry) in all {
        assert_eq!(entry["command"], command);
        assert_eq!(
            entry,
            export_command_schemas(Some(&command)).unwrap()[&command]
        );
        for field in [
            "description",
            "risk_policy",
            "offline_supported",
            "params_schema",
        ] {
            assert!(entry.get(field).is_some(), "{command}.{field}");
        }
    }
    assert_eq!(
        export_command_schemas(Some("unknown")).unwrap_err().code,
        ErrorCode::NotFound
    );
    let ordered: Value = serde_json::from_str(r#"{"z":[{"y":2,"x":1}],"a":0}"#).unwrap();
    assert_eq!(
        canonical_json(ordered).to_string(),
        r#"{"a":0,"z":[{"x":1,"y":2}]}"#
    );
}

#[tokio::test]
async fn l2_is_bound_to_command_and_parameters_and_burns_on_mismatch() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::OfflineCli);
    let approved = confirmation(&dispatcher, hooked_create()).await;
    assert!(dispatcher.core().list_instances().unwrap().is_empty());

    let mut tampered = approved.clone();
    tampered.params["hooks"]["pre_launch"] = json!("echo changed");
    for req in [tampered, approved] {
        assert_eq!(
            dispatcher
                .dispatch(req, CancellationToken::new())
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidParams,
        );
    }

    let approved = confirmation(&dispatcher, hooked_create()).await;
    let wrong_command = CallRequest {
        command: "instance.update".into(),
        ..approved.clone()
    };
    for req in [wrong_command, approved] {
        assert_eq!(
            dispatcher
                .dispatch(req, CancellationToken::new())
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidParams,
        );
    }
}

#[tokio::test]
async fn l2_uses_atomic_consume_and_never_accepts_expired_tokens() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::OfflineCli);
    let expired = confirmation(&dispatcher, hooked_create()).await;
    let key = format!("confirm:{}", expired.confirm_token.as_ref().unwrap());
    let db = dispatcher.core().db().unwrap();
    db.set_with_ttl(&key, &db.get(&key).unwrap().unwrap(), Some(0))
        .unwrap();
    let err = dispatcher
        .dispatch(expired, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    assert!(db.consume_once(&key).unwrap().is_none());

    let mut approved = confirmation(&dispatcher, hooked_create()).await;
    approved.params = serde_json::from_str(
        r#"{"hooks":{"post_exit":"echo goodbye","pre_launch":"echo local"},"mc_version":"1.21.1","name":"Sample","id":"sample"}"#,
    ).unwrap();
    let left = dispatcher.clone();
    let req = approved.clone();
    let first = tokio::spawn(async move { left.dispatch(req, CancellationToken::new()).await });
    let right = dispatcher.clone();
    let second =
        tokio::spawn(async move { right.dispatch(approved, CancellationToken::new()).await });
    let results = [first.await.unwrap(), second.await.unwrap()];
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results.into_iter().find_map(Result::err).unwrap().code,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        dispatcher
            .core()
            .load_instance("sample")
            .unwrap()
            .hooks
            .pre_launch,
        "echo local"
    );
}

#[tokio::test]
async fn normal_updates_use_appcore_and_hooks_require_confirmation() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::OfflineCli);
    create(&dispatcher).await;
    let changed = call(
        &dispatcher,
        "instance.update",
        json!({"instance_id": "sample", "name": "Edited"}),
    )
    .await
    .unwrap();
    assert_eq!(changed["mutation_rev"], 1);
    let command = request(
        "instance.update",
        json!({"instance_id": "sample", "hooks": {"post_exit": "echo approved"}}),
    );
    let confirmed = confirmation(&dispatcher, command).await;
    assert!(dispatcher
        .core()
        .load_instance("sample")
        .unwrap()
        .hooks
        .is_empty());
    let updated = dispatcher
        .dispatch(confirmed, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(updated["mutation_rev"], 2);
    assert_eq!(updated["hooks"]["post_exit"], "echo approved");
    let instance = dispatcher.core().instance_dir("sample").unwrap();
    assert!(instance.join(".dmc/snapshots").read_dir().unwrap().count() >= 2);
    let manual = call(
        &dispatcher,
        "snapshot.create",
        json!({"instance_id": "sample"}),
    )
    .await
    .unwrap();
    let snapshots = call(
        &dispatcher,
        "snapshot.list",
        json!({"instance_id": "sample"}),
    )
    .await
    .unwrap();
    assert_eq!(snapshots[0]["snapshot_id"], manual["snapshot_id"]);
}

struct Approval {
    decision: L3Decision,
    requests: Mutex<Vec<L3ApprovalRequest>>,
}

#[async_trait]
impl L3ApprovalHandler for Approval {
    async fn request_approval(&self, req: L3ApprovalRequest) -> DmcResult<L3Decision> {
        self.requests.lock().unwrap().push(req);
        Ok(self.decision)
    }
}

#[tokio::test]
async fn only_a_desktop_decision_can_allow_a_critical_delete() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    let params = json!({"instance_id": "sample"});
    let error = call(&dispatcher, "instance.delete", params.clone())
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::GuiNotConnected);

    for (decision, expected) in [
        (L3Decision::Denied, Some(ErrorCode::ApprovalDenied)),
        (L3Decision::Timeout, Some(ErrorCode::ApprovalTimeout)),
        (L3Decision::Approved, None),
    ] {
        let approval = Arc::new(Approval {
            decision,
            requests: Mutex::default(),
        });
        let desktop = dispatcher
            .clone()
            .with_l3_approval_handler(approval.clone());
        let offline = desktop.for_channel(DispatchChannel::OfflineCli);
        assert_eq!(
            call(&offline, "instance.delete", params.clone())
                .await
                .unwrap_err()
                .code,
            ErrorCode::GuiNotConnected
        );
        assert!(approval.requests.lock().unwrap().is_empty());
        let result = call(
            &desktop.for_channel(DispatchChannel::LocalHttpApi),
            "instance.delete",
            params.clone(),
        )
        .await;
        assert_eq!(result.err().map(|e| e.code), expected);
        let requests = approval.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].channel, DispatchChannel::LocalHttpApi);
        assert_eq!(requests[0].fixed_timeout_secs, 60);
        assert!(requests[0].target_summary.contains("sample"));
        assert_eq!(
            dispatcher.core().list_instances().unwrap().len(),
            usize::from(expected.is_some())
        );
    }
}

#[tokio::test]
async fn config_data_root_and_formal_save_changes_are_l3() {
    let (tmp, dispatcher) = fixture(DispatchChannel::OfflineCli);
    create(&dispatcher).await;
    for (command, params) in [
        (
            "config.update",
            json!({"data_root": tmp.path().join("new-data")}),
        ),
        (
            "saves.delete",
            json!({"instance_id": "sample", "save_name": "World"}),
        ),
        (
            "saves.restore",
            json!({"instance_id": "sample", "target_save_name": "World", "backup_zip_path": "backup.zip"}),
        ),
        (
            "crash.export_bundle",
            json!({"instance_id": "sample", "output_zip_path": tmp.path().join("export.zip")}),
        ),
        ("ai.list", json!({})),
    ] {
        assert_eq!(
            call(&dispatcher, command, params).await.unwrap_err().code,
            ErrorCode::GuiNotConnected,
            "{command}"
        );
    }
    assert!(dispatcher
        .core()
        .config_snapshot()
        .await
        .data_root
        .is_none());
    assert_eq!(
        call(&dispatcher, "config.update", json!({"ai_enabled":false}))
            .await
            .unwrap()["ai_enabled"],
        false
    );
}

#[tokio::test]
async fn workspace_paths_fail_closed_and_valid_text_uses_the_same_appcore() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::OfflineCli);
    create(&dispatcher).await;
    for rel in [
        "../escape",
        "config/../../escape",
        "SAVES/World",
        "instance.toml",
        ".dmc/pending_op.json",
    ] {
        let error = call(
            &dispatcher,
            "workspace.write",
            json!({"instance_id":"sample", "rel_path":rel, "text":"blocked"}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::SandboxViolation, "{rel}");
    }
    let path = "config/settings.txt";
    call(
        &dispatcher,
        "workspace.write",
        json!({"instance_id":"sample","rel_path":path,"text":"enabled=true"}),
    )
    .await
    .unwrap();
    assert_eq!(
        call(
            &dispatcher,
            "workspace.read",
            json!({"instance_id":"sample","rel_path":path})
        )
        .await
        .unwrap(),
        "enabled=true"
    );
}

#[tokio::test]
async fn secrets_in_errors_and_results_are_redacted() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::OfflineCli);
    let secret = "demo-secret-value-153217";
    dispatcher.core().redactor().register("test_key", secret);
    let error = call(&dispatcher, secret, json!({})).await.unwrap_err();
    assert!(!error.message.contains(secret));
    assert!(error.message.contains("<REDACTED:test_key>"));
    let mut req = create_request();
    req.params["name"] = json!(secret);
    let result = dispatcher
        .dispatch(req, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["name"], "<REDACTED:test_key>");
}

#[tokio::test]
async fn forbidden_http_commands_never_reach_approval() {
    let approval = Arc::new(Approval {
        decision: L3Decision::Approved,
        requests: Mutex::default(),
    });
    let dispatcher =
        CommandDispatcher::new(AppCore::with_defaults(), DispatchChannel::LocalHttpApi)
            .with_l3_approval_handler(approval.clone());
    for method in [
        "ai.approve",
        "approval.resolve",
        "internal.resolve_approval",
        "ui.CONFIRM_L3",
    ] {
        assert!(is_forbidden_http_command(method));
        assert_eq!(
            call(&dispatcher, method, json!({})).await.unwrap_err().code,
            ErrorCode::ApprovalDenied
        );
    }
    assert!(approval.requests.lock().unwrap().is_empty());
    assert_eq!(
        call(&dispatcher, "ai.list", json!({}))
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}

struct BlockingApproval {
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    decision: L3Decision,
    requests: Mutex<Vec<L3ApprovalRequest>>,
}

#[async_trait]
impl L3ApprovalHandler for BlockingApproval {
    async fn request_approval(&self, req: L3ApprovalRequest) -> DmcResult<L3Decision> {
        self.requests.lock().unwrap().push(req);
        self.entered.notify_one();
        self.release.notified().await;
        Ok(self.decision)
    }
}

#[tokio::test]
async fn config_update_rejects_account_wipe_requires_l2_for_proxy_and_merges_incrementally() {
    let (tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    call(
        &dispatcher,
        "auth.create_offline",
        json!({"username": "Steve", "set_as_default": true}),
    )
    .await
    .unwrap();

    // 1. 不再接受 `{"config": ...}` 或 `{"accounts": []}` 批量覆写账号。
    for bad in [
        json!({"config": dispatcher.core().config_snapshot().await}),
        json!({"accounts": []}),
        json!({"data_root": "relative/path"}),
    ] {
        assert_eq!(
            call(&dispatcher, "config.update", bad)
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidParams
        );
    }

    // 2. 修改代理配置触发 L2 `ConfirmationRequired`，携有效口令后生效。
    let mut net = dispatcher.core().config_snapshot().await.network;
    net.proxy_kind = crate::types::ProxyKind::Http;
    net.proxy_host = Some("127.0.0.1".into());
    net.proxy_port = Some(7890);
    let proxy_req = request("config.update", json!({"network": net}));
    let approved = confirmation(&dispatcher, proxy_req).await;
    let updated = dispatcher
        .dispatch(approved, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(updated["network"]["proxy_port"], 7890);

    // 3. L3 改 `data_root` 审批在锁外等待：期间并发新增的账号不得阻塞也不得在审批通过后被旧快照抹掉。
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let approval = Arc::new(BlockingApproval {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        decision: L3Decision::Approved,
        requests: Mutex::default(),
    });
    let desktop = dispatcher.clone().with_l3_approval_handler(approval);
    let new_root = tmp.path().join("migrated-data");
    let update_fut = call(&desktop, "config.update", json!({"data_root": new_root}));
    let concurrent_auth = async {
        entered.notified().await;
        call(
            &desktop,
            "auth.create_offline",
            json!({"username": "Alex", "set_as_default": false}),
        )
        .await
        .unwrap();
        release.notify_one();
    };
    let (res, ()) = tokio::join!(update_fut, concurrent_auth);
    let final_cfg = res.unwrap();
    assert_eq!(final_cfg["data_root"], json!(new_root));
    assert_eq!(final_cfg["accounts"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn launch_l3_displays_extra_jvm_args_and_version_validation_accepts_plus() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    call(
        &dispatcher,
        "instance.create",
        json!({
            "id": "quilt_pack",
            "name": "Quilt Pack",
            "mc_version": "1.20.1",
            "loader": "quilt",
            "loader_version": "0.26.0+build.132"
        }),
    )
    .await
    .unwrap();
    let mut inst = dispatcher.core().load_instance("quilt_pack").unwrap();
    inst.runtime.extra_jvm_args = vec!["-javaagent:/tmp/inspect.jar".into()];
    dispatcher.core().save_instance(&mut inst).await.unwrap();

    let approval = Arc::new(Approval {
        decision: L3Decision::Denied,
        requests: Mutex::default(),
    });
    let desktop = dispatcher
        .clone()
        .with_l3_approval_handler(approval.clone());
    let err = call(&desktop, "mc.launch", json!({"instance_id": "quilt_pack"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ApprovalDenied);
    let reqs = approval.requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert!(
        reqs[0]
            .target_summary
            .contains("-javaagent:/tmp/inspect.jar"),
        "target_summary must expose extra_jvm_args: {}",
        reqs[0].target_summary
    );
}

#[path = "tests_gui.rs"]
mod tests_gui;
