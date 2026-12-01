//! 统一调度、确认口令、风险门禁与真实应用入口的离线验证。

use std::sync::Mutex;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::mc::InstanceSubdirKind;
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
async fn formal_mod_list_accepts_null_clone_id_and_rejects_other_unknown_fields() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::OfflineCli);
    create(&dispatcher).await;
    let list = call(&dispatcher, "mod.list", json!({"id":"sample"}))
        .await
        .unwrap();
    let with_null = json!({"id":"sample", "clone_id":null});
    assert_eq!(
        call(&dispatcher, "mod.list", with_null).await.unwrap(),
        list
    );
    let unknown = json!({"id":"sample", "clone_id":null, "extra":true});
    assert_eq!(
        call(&dispatcher, "mod.list", unknown)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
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
    call(
        &dispatcher,
        "snapshot.delete",
        json!({"instance_id": "sample", "snapshot_id": manual["snapshot_id"]}),
    )
    .await
    .unwrap();
    let after = call(
        &dispatcher,
        "snapshot.list",
        json!({"instance_id": "sample"}),
    )
    .await
    .unwrap();
    assert!(!after
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["snapshot_id"] == manual["snapshot_id"]));
}

#[tokio::test]
async fn instance_import_requires_l3_approval_and_creates_instance_from_mrpack() {
    use std::io::Write;
    let (temp, cli) = fixture(DispatchChannel::OfflineCli);
    let core = cli.core().clone();
    let pack = temp.path().join("skytech.mrpack");
    {
        let file = std::fs::File::create(&pack).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("modrinth.index.json", opts).unwrap();
        zip.write_all(
            json!({
                "formatVersion": 1,
                "game": "minecraft",
                "versionId": "2.1.0",
                "name": "SkyTech",
                "dependencies": { "minecraft": "1.21.8", "fabric-loader": "0.16.14" },
                "files": []
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        zip.start_file("overrides/config/sky.toml", opts).unwrap();
        zip.write_all(b"enabled = true\n").unwrap();
        zip.finish().unwrap();
    }

    // Without desktop L3 approval handler, offline CLI / headless must fail with GUI_NOT_CONNECTED.
    let err = call(
        &cli,
        "instance.import",
        json!({ "archive_path": pack, "install_core": false }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::GuiNotConnected);

    // With desktop L3 approval, instance is created and overrides are extracted safely.
    let approval = Arc::new(Approval {
        decision: L3Decision::Approved,
        requests: Mutex::new(Vec::new()),
    });
    let desktop = CommandDispatcher::new(core.clone(), DispatchChannel::DesktopUi)
        .with_l3_approval_handler(approval.clone());
    let report = call(
        &desktop,
        "instance.import",
        json!({ "archive_path": pack, "name": "SkyTech 本地版", "install_core": false }),
    )
    .await
    .unwrap();
    assert_eq!(approval.requests.lock().unwrap().len(), 1);
    assert_eq!(report["name"], "SkyTech 本地版");
    assert_eq!(report["mc_version"], "1.21.8");
    assert_eq!(report["loader"], "fabric");
    assert_eq!(report["extracted_files"], 1);
    let id = report["instance_id"].as_str().unwrap();
    assert_eq!(
        std::fs::read_to_string(core.instance_dir(id).unwrap().join("config/sky.toml")).unwrap(),
        "enabled = true\n"
    );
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
        assert_eq!(
            requests[0].safety_timeout(),
            std::time::Duration::from_secs(65)
        );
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

#[path = "launch_trust_tests.rs"]
mod launch_trust_tests;
#[path = "tests_astra.rs"]
mod tests_astra;
#[path = "tests_gui.rs"]
mod tests_gui;
#[cfg(unix)]
#[path = "tests_launch_stages.rs"]
mod tests_launch_stages;
#[path = "tests_offline_launch.rs"]
mod tests_offline_launch;
#[path = "tests_parity.rs"]
mod tests_parity;

#[test]
fn l3_decision_uses_frontend_variant_names() {
    for (decision, name) in [
        (L3Decision::Approved, "Approved"),
        (L3Decision::Denied, "Denied"),
        (L3Decision::Timeout, "Timeout"),
    ] {
        let value = serde_json::to_value(decision).unwrap();
        assert_eq!(value, name);
        assert_eq!(
            serde_json::from_value::<L3Decision>(value).unwrap(),
            decision
        );
    }
}

#[tokio::test]
async fn mc_online_commands_and_launch_without_manifest_pause_when_mirrors_are_disabled() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    for mirror in ["bmclapi", "mojang"] {
        assert!(dispatcher
            .core()
            .mirrors()
            .set_mirror_enabled(mirror, false));
    }
    for (command, params) in [
        ("mc.list_versions", json!({})),
        (
            "mc.list_loader_versions",
            json!({"mc_version":"1.21.1", "loader":"vanilla"}),
        ),
        (
            "mc.list_loader_versions",
            json!({"mc_version":"1.21.1", "loader":"fabric"}),
        ),
        (
            "mc.list_loader_versions",
            json!({"mc_version":"1.21.1", "loader":"neoforge"}),
        ),
        (
            "mc.list_loader_versions",
            json!({"mc_version":"1.21.1", "loader":"forge"}),
        ),
        (
            "mc.list_loader_versions",
            json!({"mc_version":"1.21.1", "loader":"quilt"}),
        ),
    ] {
        let err = call(&dispatcher, command, params).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::PausedNoMirror, "{command}");
    }
    create(&dispatcher).await;
    for loader in [crate::LoaderKind::Vanilla, crate::LoaderKind::Fabric] {
        let mut instance = dispatcher.core().load_instance("sample").unwrap();
        instance.game.loader = loader;
        instance.game.loader_version = "0.16.10".into();
        dispatcher
            .core()
            .save_instance(&mut instance)
            .await
            .unwrap();
        for command in ["mc.install_instance", "mc.launch"] {
            let err = call(&dispatcher, command, json!({"instance_id":"sample"}))
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::PausedNoMirror, "{command}");
            if command == "mc.launch" {
                assert!(err.message.contains("1.21.1.json"), "{err}");
            }
        }
    }
}

#[tokio::test]
async fn mc_install_rejects_unsafe_cached_version_and_asset_index_before_download() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;

    let pool = crate::mc::SharedPool::from_data_root(&dispatcher.core().paths().unwrap().data_root);
    let version_path = pool.version_json_path("1.21.1").unwrap();
    std::fs::create_dir_all(version_path.parent().unwrap()).unwrap();
    let mut manifest = json!({"id":"1.21.1","mainClass":"Main"});
    let artifact = |path: &str| {
        json!({
            "url": "https://example.invalid/lib.jar",
            "size": 1,
            "sha1": "0000000000000000000000000000000000000000",
            "path": path
        })
    };
    let index = |id: &str| {
        json!({
            "id": id,
            "url": "https://example.invalid/assets.json",
            "size": 1,
            "sha1": "0000000000000000000000000000000000000000"
        })
    };
    let malicious = [
        json!({"assetIndex":index("../../evil")}),
        json!({"libraries":[{"name":"g:a:v","downloads":{"artifact":artifact("../../../outside.jar")}}]}),
        json!({"libraries":[{"name":"g:a:v","downloads":{"artifact":artifact(r"C:\evil.jar")}}]}),
        json!({"libraries":[{"name":"g:a:v","downloads":{"classifiers":{"natives-windows":artifact("NUL.jar")}}}]}),
        json!({"assetIndex":index("safe-index")}),
    ];
    let index_path = pool.asset_index_path("safe-index").unwrap();
    std::fs::create_dir_all(index_path.parent().unwrap()).unwrap();
    let index_bytes = br#"{"objects":{"unsafe":{"hash":"../../escape","size":1}}}"#;
    std::fs::write(&index_path, index_bytes).unwrap();
    for entry in malicious {
        manifest.as_object_mut().unwrap().remove("assetIndex");
        manifest.as_object_mut().unwrap().remove("libraries");
        manifest
            .as_object_mut()
            .unwrap()
            .extend(entry.as_object().unwrap().clone());
        let bytes = serde_json::to_vec(&manifest).unwrap();
        std::fs::write(&version_path, &bytes).unwrap();
        let err = call(
            &dispatcher,
            "mc.install_instance",
            json!({"instance_id":"sample","download_assets":false}),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams, "{manifest}");
        assert_eq!(std::fs::read(&version_path).unwrap(), bytes);
        assert_eq!(std::fs::read(&index_path).unwrap(), index_bytes);
        for directory in [version_path.parent().unwrap(), index_path.parent().unwrap()] {
            assert_eq!(std::fs::read_dir(directory).unwrap().count(), 1);
        }
    }
}

#[tokio::test]
async fn log_read_decodes_utf16le_and_removes_secrets() {
    let temp = tempfile::tempdir().unwrap();
    let paths =
        crate::storage::FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    let core = crate::AppCore::open(paths).unwrap();
    let dispatcher =
        crate::commands::CommandDispatcher::new(core, crate::commands::DispatchChannel::DesktopUi);
    let invoke = |command: &str, params| {
        dispatcher.dispatch(
            crate::CallRequest {
                command: command.to_owned(),
                params,
                confirm_token: None,
            },
            tokio_util::sync::CancellationToken::new(),
        )
    };
    invoke(
        "instance.create",
        serde_json::json!({"id":"utf16-log","name":"Log","mc_version":"1.21.1"}),
    )
    .await
    .unwrap();
    let root = dispatcher.core().instance_dir("utf16-log").unwrap();
    let log_dir = root.join(".dmc/game_logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    let text = "游戏启动\r\nAuthorization: Bearer game-log-private-value\r\n";
    let bytes: Vec<_> = std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(log_dir.join("test.log"), bytes).unwrap();
    let params = serde_json::json!({"instance_id":"utf16-log","run_id":"test","tail_lines":2});
    let response = invoke("log.read", params.clone()).await.unwrap();
    assert_eq!(
        response["lines"],
        serde_json::json!(["游戏启动", "Authorization: Bearer <REDACTED:token>"])
    );
    std::fs::write(log_dir.join("test.log"), b"private\0\x96").unwrap();
    let response = invoke("log.read", params).await.unwrap();
    assert_eq!(
        response["lines"],
        serde_json::json!(["<REDACTED:binary_or_unrecognized_encoding_omitted>"])
    );
}

#[cfg(unix)]
#[tokio::test]
async fn non_vanilla_profile_resolution_skips_managed_java_probe() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    let data = &dispatcher.core().paths().unwrap().data_root;
    let pool = crate::mc::SharedPool::from_data_root(data);
    let fake_java = pool.runtimes_dir().join("test/bin/java");
    fs::create_dir_all(fake_java.parent().unwrap()).unwrap();
    fs::write(&fake_java, "#!/bin/sh\necho probe >> \"$0.count\"\n").unwrap();
    fs::set_permissions(&fake_java, fs::Permissions::from_mode(0o700)).unwrap();
    let candidates = crate::java::discover_java_candidates(Some(data));
    assert!(candidates.contains(&(fake_java.canonicalize().unwrap(), true)));

    let path = pool.version_json_path("1.21.1").unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, br#"{"id":"1.21.1","mainClass":"Main"}"#).unwrap();
    for mirror in ["mojang", "bmclapi"] {
        dispatcher
            .core()
            .mirrors()
            .set_mirror_enabled(mirror, false);
    }
    for loader in [
        crate::LoaderKind::Fabric,
        crate::LoaderKind::Forge,
        crate::LoaderKind::NeoForge,
        crate::LoaderKind::Quilt,
    ] {
        let mut instance = dispatcher.core().load_instance("sample").unwrap();
        instance.game.loader = loader;
        instance.game.loader_version = "1.0.0".into();
        dispatcher
            .core()
            .save_instance(&mut instance)
            .await
            .unwrap();
        let error = call(
            &dispatcher,
            "mc.export_script",
            json!({"instance_id":"sample"}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::PausedNoMirror);
        assert!(!fake_java.with_extension("count").exists(), "{loader:?}");
    }
}

#[tokio::test]
async fn assets_disabled_rejects_fresh_unsafe_index_before_publication() {
    use sha1::{Digest, Sha1};

    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    let pool = crate::mc::SharedPool::from_data_root(&dispatcher.core().paths().unwrap().data_root);
    let index = pool.asset_index_path("test").unwrap();
    let version = pool.version_json_path("1.21.1").unwrap();
    let bytes = br#"{"objects":{"bad":{"hash":"../outside","size":1}}}"#;
    std::fs::create_dir_all(index.parent().unwrap()).unwrap();
    std::fs::write(index.with_extension("json.incoming"), bytes).unwrap();
    std::fs::create_dir_all(version.parent().unwrap()).unwrap();
    let manifest = json!({
        "id":"1.21.1", "mainClass":"Main",
        "assetIndex":{"id":"test","sha1":hex::encode(Sha1::digest(bytes)),"size":bytes.len(),"url":"https://example.invalid/index.json"}
    });
    std::fs::write(version, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let err = call(
        &dispatcher,
        "mc.install_instance",
        json!({"instance_id":"sample","download_assets":false}),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    assert!(!index.exists());
    assert!(!index.with_extension("json.incoming").exists());
}

#[tokio::test]
async fn installing_instance_blocks_only_own_launch_and_allows_other_instances() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    call(
        &dispatcher,
        "instance.create",
        json!({"id":"playable","name":"Playable","mc_version":"1.21.1","loader":"vanilla","loader_version":""}),
    )
    .await
    .unwrap();

    for mirror in ["bmclapi", "mojang"] {
        assert!(dispatcher
            .core()
            .mirrors()
            .set_mirror_enabled(mirror, false));
    }
    let guard_a = dispatcher.core().begin_instance_install("sample").unwrap();
    assert!(dispatcher.core().is_instance_installing("sample"));
    assert!(!dispatcher.core().is_instance_installing("playable"));

    // 同一实例重复安装被拒，但另一实例可以并行安装。
    let dup_err = dispatcher
        .core()
        .begin_instance_install("sample")
        .unwrap_err();
    assert_eq!(dup_err.code, ErrorCode::InstanceBusy);

    // 正在安装的实例禁止启动，立刻返回 INSTANCE_BUSY。
    let err_self = call(&dispatcher, "mc.launch", json!({"instance_id":"sample"}))
        .await
        .unwrap_err();
    assert_eq!(err_self.code, ErrorCode::InstanceBusy);

    // 其他实例不受正在安装实例的影响（不会触发 INSTANCE_BUSY，正常进入自身版本文件检查）。
    let err_other = call(&dispatcher, "mc.launch", json!({"instance_id":"playable"}))
        .await
        .unwrap_err();
    assert_eq!(err_other.code, ErrorCode::PausedNoMirror);
    assert!(err_other.message.contains("1.21.1.json"), "{err_other}");

    // 释放安装守卫后，原实例解除安装态拦截。
    drop(guard_a);
    assert!(!dispatcher.core().is_instance_installing("sample"));
    let err_after = call(&dispatcher, "mc.launch", json!({"instance_id":"sample"}))
        .await
        .unwrap_err();
    assert_eq!(err_after.code, ErrorCode::PausedNoMirror);
    assert!(err_after.message.contains("1.21.1.json"), "{err_after}");
}

#[tokio::test]
async fn change_loader_updates_instance_with_snapshot_and_validates_version() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;

    let bad = call(
        &dispatcher,
        "mc.change_loader",
        json!({"instance_id":"sample","loader":"fabric","loader_version":"","install_core":false}),
    )
    .await
    .unwrap_err();
    assert_eq!(bad.code, ErrorCode::InvalidParams);

    let res = call(
        &dispatcher,
        "mc.change_loader",
        json!({"instance_id":"sample","loader":"fabric","loader_version":"0.16.14","install_core":false}),
    )
    .await
    .unwrap();
    assert_eq!(res["instance"]["game"]["loader"], "fabric");
    assert_eq!(res["instance"]["game"]["loader_version"], "0.16.14");
    assert!(!dispatcher
        .core()
        .list_instance_snapshots("sample")
        .await
        .unwrap()
        .is_empty());

    let back = call(
        &dispatcher,
        "mc.change_loader",
        json!({"instance_id":"sample","loader":"vanilla","loader_version":"","install_core":false}),
    )
    .await
    .unwrap();
    assert_eq!(back["instance"]["game"]["loader"], "vanilla");
    assert_eq!(back["instance"]["game"]["loader_version"], "");
}

struct AllowAllL3;

#[async_trait]
impl L3ApprovalHandler for AllowAllL3 {
    async fn request_approval(&self, _request: L3ApprovalRequest) -> DmcResult<L3Decision> {
        Ok(L3Decision::Approved)
    }
}

#[tokio::test]
async fn export_instance_enforces_l3_gate_and_writes_mrpack() {
    let (tmp, dispatcher) = fixture(DispatchChannel::LocalHttpApi);
    create(&dispatcher).await;
    let out_path = tmp.path().join("pack.mrpack");

    // 无桌面 L3 审批器时必须硬拒 GUI_NOT_CONNECTED（INV-03）。
    let denied = call(
        &dispatcher,
        "instance.export",
        json!({"instance_id":"sample","format":"mrpack","output_path":out_path}),
    )
    .await
    .unwrap_err();
    assert_eq!(denied.code, ErrorCode::GuiNotConnected);
    assert!(!out_path.exists());

    // 绑定桌面端真人类 L3 审批器后允许导出并排除 .dmc/。
    let desktop = CommandDispatcher::new(dispatcher.core().clone(), DispatchChannel::DesktopUi)
        .with_l3_approval_handler(Arc::new(AllowAllL3));
    let root = desktop
        .core()
        .resolve_instance_subdir("sample", InstanceSubdirKind::Root)
        .unwrap();
    std::fs::create_dir_all(root.join("mods")).unwrap();
    std::fs::write(root.join("mods/demo.jar"), b"jar").unwrap();
    std::fs::create_dir_all(root.join(".dmc")).unwrap();
    std::fs::write(root.join(".dmc/secret.txt"), b"private").unwrap();

    let report = call(
        &desktop,
        "instance.export",
        json!({"instance_id":"sample","format":"mrpack","output_path":out_path,"name":"SamplePack"}),
    )
    .await
    .unwrap();
    assert_eq!(report["file_count"], 1);
    assert!(out_path.is_file());
    let inspected = crate::mc::modpack::inspect_modpack_archive(&out_path).unwrap();
    assert_eq!(inspected.name, "SamplePack");
    assert_eq!(inspected.override_file_count, 1);
}

#[path = "tests_wave1.rs"]
mod wave1;

#[tokio::test]
async fn active_run_snapshot_includes_clone_identity_and_omits_exited_runs() {
    let (_temp, dispatcher) = fixture(DispatchChannel::OfflineCli);
    let db = dispatcher.core().db().unwrap();
    db.insert_run_starting("formal", "sample", None).unwrap();
    db.insert_run_starting("trial", "sample", Some("clone_id"))
        .unwrap();
    db.mark_run_exited("formal").unwrap();
    let runs = call(&dispatcher, "mc.list_active_runs", json!({}))
        .await
        .unwrap();
    let runs = runs.as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["clone_id"], "clone_id");
    assert_eq!(runs[0]["state"], "STARTING");
}

#[tokio::test]
async fn active_tasks_snapshot_tracks_download_without_subscribers_and_clears_on_drop() {
    use crate::{AssetKind, DownloadItem};
    let (temp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    let core = dispatcher.core();
    let install = core.begin_instance_install("InstallCase").unwrap();
    use crate::net::downloader::staging::{bind_destination, lock_destination};
    let path = temp.path().join("file.jar");
    let target = bind_destination(&path).await.unwrap();
    let token = CancellationToken::new();
    let _held = lock_destination(&target, &token, &token).await.unwrap();
    let item = DownloadItem {
        url: "https://example.invalid/file".into(),
        asset_kind: AssetKind::Mod,
        dest_path: path,
        expected_size: None,
        hash: None,
        allow_mirrors: false,
    };
    let mut dl = Box::pin(core.downloader().download_one_with_call_id(
        "mod.install",
        Some("call1".into()),
        item,
        CancellationToken::new(),
    ));
    assert!(futures_util::poll!(&mut dl).is_pending());
    let snapshot = call(&dispatcher, "tasks.list_active", json!({}))
        .await
        .unwrap();
    assert_eq!(snapshot["tasks"][0]["call_id"], "call1");
    assert_eq!(snapshot["installing_instances"], json!(["InstallCase"]));
    drop(dl);
    drop(install);
    let idle = call(&dispatcher, "tasks.list_active", json!({}))
        .await
        .unwrap();
    assert_eq!(idle, json!({"tasks":[], "installing_instances":[]}));
}
