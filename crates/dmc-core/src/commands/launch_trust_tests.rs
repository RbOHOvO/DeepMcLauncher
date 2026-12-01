//! 从正式命令入口验证桌面启动指纹、L3 输入策略和原生目录权限。

use super::tests_offline_launch::{expect_correct_main_class, installed};
use super::*;
use crate::storage::launch_trust::{runtime_fingerprint_sha256, trust_key};
use crate::storage::ConfigStore;
use crate::{JavaMode, LoaderKind};

fn recorder(decision: L3Decision) -> Arc<Approval> {
    Arc::new(Approval {
        decision,
        requests: Mutex::default(),
    })
}

#[test]
fn fingerprint_covers_exact_java_fields_and_argument_boundaries() {
    let runtime = crate::RuntimeSpec {
        java_mode: JavaMode::Custom,
        java_path: "jdk/bin/java".into(),
        extra_jvm_args: vec!["-Da=b".into(), "-Dc=d".into()],
        ..Default::default()
    };
    let digest = runtime_fingerprint_sha256(&runtime);
    for changed in [
        crate::RuntimeSpec {
            java_mode: JavaMode::Auto,
            ..runtime.clone()
        },
        crate::RuntimeSpec {
            java_path: "jdk/bin/javA".into(),
            ..runtime.clone()
        },
        crate::RuntimeSpec {
            extra_jvm_args: vec![runtime.extra_jvm_args.join(" ")],
            ..runtime.clone()
        },
        crate::RuntimeSpec {
            extra_jvm_args: vec!["-Dc=d".into(), "-Da=b".into()],
            ..runtime.clone()
        },
    ] {
        assert_ne!(runtime_fingerprint_sha256(&changed), digest);
    }
    assert_eq!(
        runtime_fingerprint_sha256(&crate::RuntimeSpec {
            window_width: 1234,
            ..runtime
        }),
        digest
    );
}

#[tokio::test]
async fn launch_trust_is_persistent_desktop_only_and_bound_to_exact_runtime() {
    let (_temp, dispatcher, pool) = installed(LoaderKind::Vanilla).await;
    let mut instance = dispatcher.core().load_instance("sample").unwrap();
    instance.runtime.extra_jvm_args = vec!["-Dflag=1".into()];
    instance.runtime.java_mode = JavaMode::Custom;
    let java_name = if cfg!(windows) {
        "test-java.cmd"
    } else {
        "test-java"
    };
    instance.runtime.java_path = pool.runtimes_dir().join(java_name).display().to_string();
    dispatcher
        .core()
        .save_instance(&mut instance)
        .await
        .unwrap();

    let approve = recorder(L3Decision::Approved);
    let paths = dispatcher.core().paths().unwrap().clone();
    let desktop = dispatcher.with_l3_approval_handler(approve.clone());
    expect_correct_main_class(&desktop).await;
    expect_correct_main_class(&desktop).await;
    {
        let requests = approve.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].channel, DispatchChannel::DesktopUi);
        assert!(!requests[0].require_typed_confirmation);
        assert_eq!(requests[0].fixed_timeout_secs, 60);
        assert_eq!(requests[0].origin_session_id, None);
    }
    drop(desktop);

    let deny = recorder(L3Decision::Denied);
    let desktop = CommandDispatcher::new(
        AppCore::open(paths.clone()).unwrap(),
        DispatchChannel::DesktopUi,
    )
    .with_l3_approval_handler(deny.clone());
    expect_correct_main_class(&desktop).await;
    assert!(deny.requests.lock().unwrap().is_empty());
    let params = json!({"instance_id":"sample"});
    let ai = desktop.for_ai_turn("session", Some("turn"));
    let http = ai.for_channel(DispatchChannel::LocalHttpApi);
    for dispatcher in [&ai, &http] {
        assert_eq!(
            call(dispatcher, "mc.launch", params.clone())
                .await
                .unwrap_err()
                .code,
            ErrorCode::ApprovalDenied
        );
    }
    {
        let requests = deny.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].channel, DispatchChannel::AiAgent);
        assert_eq!(requests[0].origin_session_id.as_deref(), Some("session"));
        assert_eq!(requests[0].origin_turn_id.as_deref(), Some("turn"));
        assert_eq!(requests[1].channel, DispatchChannel::LocalHttpApi);
        assert_eq!(requests[1].origin_session_id, None);
        assert_eq!(requests[1].origin_turn_id, None);
    }
    let offline = desktop.for_channel(DispatchChannel::OfflineCli);
    assert_eq!(
        call(&offline, "mc.launch", params.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::GuiNotConnected
    );

    instance.runtime.extra_jvm_args[0] = "-Dflag=2".into();
    desktop.core().save_instance(&mut instance).await.unwrap();
    assert_eq!(
        call(&desktop, "mc.launch", params.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::ApprovalDenied
    );
    let reapprove = desktop.clone().with_l3_approval_handler(approve.clone());
    expect_correct_main_class(&reapprove).await;
    instance.runtime.java_path.push('2');
    desktop.core().save_instance(&mut instance).await.unwrap();
    assert_eq!(
        call(&desktop, "mc.launch", params.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::ApprovalDenied
    );
    instance.runtime.java_path.pop();
    desktop.core().save_instance(&mut instance).await.unwrap();
    expect_correct_main_class(&reapprove).await;
    assert_eq!(approve.requests.lock().unwrap().len(), 3);
    let key = trust_key(&paths, "sample");
    assert!(desktop.core().db().unwrap().get(&key).unwrap().is_some());
    call(&reapprove, "instance.delete", params).await.unwrap();
    assert_eq!(desktop.core().db().unwrap().get(&key).unwrap(), None);
}

#[tokio::test]
async fn l3_only_destructive_commands_require_typed_confirmation() {
    let (temp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    let deny = recorder(L3Decision::Denied);
    let dispatcher = dispatcher.with_l3_approval_handler(deny.clone());
    for (command, params, typed) in [
        ("instance.delete", json!({"instance_id":"sample"}), true),
        (
            "saves.delete",
            json!({"instance_id":"sample","save_name":"World"}),
            true,
        ),
        (
            "config.update",
            json!({"data_root":temp.path().join("new")}),
            false,
        ),
        (
            "crash.export_bundle",
            json!({"instance_id":"sample","output_zip_path":temp.path().join("export.zip")}),
            false,
        ),
    ] {
        assert_eq!(
            call(&dispatcher, command, params).await.unwrap_err().code,
            ErrorCode::ApprovalDenied,
            "{command}"
        );
        let req = deny.requests.lock().unwrap().pop().unwrap();
        assert_eq!(req.command, command);
        assert_eq!(req.require_typed_confirmation, typed);
        assert_eq!(req.fixed_timeout_secs, 60);
    }
    for command in [
        "instance.remove",
        "saves.remove",
        "saves.restore",
        "saves.overwrite",
    ] {
        assert!(command_requires_typed_confirmation(command));
    }
}

#[tokio::test]
async fn os_picked_data_root_only_commits_a_valid_desktop_selection() {
    let (temp, desktop) = fixture(DispatchChannel::DesktopUi);
    let root = Some(temp.path().join("picked"));
    let store = ConfigStore::new(&desktop.core().paths().unwrap().app_dir);
    let mut events = desktop.core().events().subscribe();
    for channel in [
        DispatchChannel::AiAgent,
        DispatchChannel::LocalHttpApi,
        DispatchChannel::OfflineCli,
    ] {
        assert_eq!(
            desktop
                .for_channel(channel)
                .apply_os_picked_data_root(root.clone(), CancellationToken::new())
                .await
                .unwrap_err()
                .code,
            ErrorCode::ApprovalDenied
        );
    }
    assert_eq!(
        desktop
            .apply_os_picked_data_root(Some("relative".into()), CancellationToken::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        desktop
            .apply_os_picked_data_root(root.clone(), cancelled)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Cancelled
    );
    assert!(events.try_recv().is_err());
    let denied = desktop
        .clone()
        .with_l3_approval_handler(recorder(L3Decision::Denied));
    assert_eq!(
        denied
            .apply_os_picked_data_root(root.clone(), CancellationToken::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::ApprovalDenied
    );
    assert!(store.load().unwrap().data_root.is_none());
    let approved = recorder(L3Decision::Approved);
    let desktop = desktop.with_l3_approval_handler(approved.clone());
    for selection in [root, None] {
        let updated = desktop
            .apply_os_picked_data_root(selection.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(updated.data_root, selection);
        assert_eq!(store.load().unwrap().data_root, selection);
        assert_eq!(
            events.try_recv().unwrap().topic,
            crate::TOPIC_APP_CAPABILITIES
        );
        assert_eq!(
            events.try_recv().unwrap().topic,
            crate::TOPIC_CONFIG_CHANGED
        );
    }
    let requests = approved.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests
        .iter()
        .all(|r| r.command == "config.update" && r.fixed_timeout_secs == 60));
    assert!(export_command_schemas(Some("apply_os_picked_data_root")).is_err());
}

#[tokio::test]
async fn launch_trust_rejects_configuration_drift_during_the_popup() {
    let (_temp, desktop) = fixture(DispatchChannel::DesktopUi);
    create(&desktop).await;
    let mut config = desktop.core().load_instance("sample").unwrap();
    config.runtime.extra_jvm_args = vec!["-Dsetting=1".into()];
    desktop.core().save_instance(&mut config).await.unwrap();
    let approval = Arc::new(BlockingApproval {
        entered: Arc::default(),
        release: Arc::default(),
        decision: L3Decision::Approved,
        requests: Mutex::default(),
    });
    let desktop = desktop.with_l3_approval_handler(approval.clone());
    let launch = call(&desktop, "mc.launch", json!({"instance_id":"sample"}));
    let edit = async {
        approval.entered.notified().await;
        config.runtime.extra_jvm_args[0] = "-Dsetting=2".into();
        desktop.core().save_instance(&mut config).await.unwrap();
        approval.release.notify_one();
    };
    let (result, ()) = tokio::join!(launch, edit);
    assert_eq!(result.unwrap_err().code, ErrorCode::CloneBaseConflict);
    let key = trust_key(desktop.core().paths().unwrap(), "sample");
    assert_eq!(desktop.core().db().unwrap().get(&key).unwrap(), None);
}

#[tokio::test]
async fn os_picked_data_root_rejects_drift_during_approval() {
    let (temp, desktop) = fixture(DispatchChannel::DesktopUi);
    let approval = Arc::new(BlockingApproval {
        entered: Arc::default(),
        release: Arc::default(),
        decision: L3Decision::Approved,
        requests: Mutex::default(),
    });
    let desktop = desktop.with_l3_approval_handler(approval.clone());
    let picked = desktop
        .apply_os_picked_data_root(Some(temp.path().join("picked")), CancellationToken::new());
    let other = temp.path().join("concurrent");
    let change = async {
        approval.entered.notified().await;
        desktop
            .core()
            .mutate_config(|config| {
                config.data_root = Some(other.clone());
                Ok(())
            })
            .await
            .unwrap();
        approval.release.notify_one();
    };
    let (result, ()) = tokio::join!(picked, change);
    assert_eq!(result.unwrap_err().code, ErrorCode::CloneBaseConflict);
    assert_eq!(
        desktop.core().config_snapshot().await.data_root,
        Some(other)
    );
}
