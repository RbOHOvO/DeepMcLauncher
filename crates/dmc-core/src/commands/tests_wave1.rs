//! Wave 1 dispatcher compatibility, concurrency, approvals, and event regressions.

use super::*;

#[test]
fn proxy_username_preserves_device_prompt_field_names() {
    let redactor = Redactor::default();
    redactor.register("proxy_user", "user");
    let result = redact_value(&redactor, json!({"user_code":"ABCD", "message":"user"}));
    assert_eq!(
        result,
        json!({"user_code":"ABCD", "message":"<REDACTED:proxy_user>"})
    );
}

#[test]
fn dynamic_map_keys_do_not_change_protocol_keys_in_their_values() {
    let redactor = Redactor::default();
    redactor.register("proxy_user", "user");
    let result = redact_value(
        &redactor,
        json!({"resolved":{"user_id":{"user_code":"user"}}}),
    );
    assert_eq!(
        result["resolved"]["<REDACTED:proxy_user>_id"]["user_code"],
        "<REDACTED:proxy_user>"
    );
}

#[tokio::test]
async fn offline_desktop_commands_report_exit_four_before_resource_lookup() {
    let (tmp, cli) = fixture(DispatchChannel::OfflineCli);
    for (command, params) in [
        ("ai.session_list", json!({})),
        (
            "instance.create_shortcut",
            json!({"instance_id":"missing","target_dir":tmp.path()}),
        ),
        ("instance.delete", json!({"instance_id":"missing"})),
        (
            "saves.delete",
            json!({"instance_id":"missing","save_name":"World"}),
        ),
        (
            "saves.restore",
            json!({"instance_id":"missing","target_save_name":"World","backup_zip_path":"backup.zip"}),
        ),
        (
            "instance.export",
            json!({"instance_id":"missing","format":"mrpack","output_path":tmp.path().join("x.mrpack")}),
        ),
    ] {
        let error = call(&cli, command, params).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::GuiNotConnected);
        assert_eq!(error.exit_code(), 4);
    }
    let error = call(
        &cli,
        "instance.export",
        json!({"instance_id":"missing","format":"mrpack","output_path":"x.mrpack"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidParams);
}

#[tokio::test]
async fn approval_names_destination_kind_and_every_import() {
    let (tmp, dispatch) = fixture(DispatchChannel::DesktopUi);
    let approval = Arc::new(Approval {
        decision: L3Decision::Denied,
        requests: Mutex::default(),
    });
    let desktop = dispatch.with_l3_approval_handler(approval.clone());
    let files: Vec<_> = (1..=8)
        .map(|i| tmp.path().join(format!("asset-{i}.zip")))
        .collect();
    assert_eq!(
        call(
            &desktop,
            "content.import_local",
            json!({"instance_id":"sample","kind":"shader_packs","paths":files})
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::ApprovalDenied
    );
    let requests = approval.requests.lock().unwrap();
    let summary = &requests[0].target_summary;
    assert!(summary.contains("sample") && summary.contains("shader_packs"));
    for file in files {
        assert!(summary.contains(&file.display().to_string()));
    }
}

#[tokio::test]
async fn workspace_write_compares_preconditions_before_advancing_revision() {
    let (_tmp, cli) = fixture(DispatchChannel::OfflineCli);
    create(&cli).await;
    let mut p = json!({"instance_id":"sample","rel_path":"config/test.txt","text":"first","expected_absent":true});
    let created = call(&cli, "workspace.write", p.clone()).await.unwrap();
    assert_eq!(
        call(&cli, "workspace.write", p.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    p["expected_absent"] = false.into();
    p["expected_sha256"] = created["after_sha256"].clone();
    p["text"] = "next".into();
    call(&cli, "workspace.write", p.clone()).await.unwrap();
    assert_eq!(
        call(&cli, "workspace.write", p).await.unwrap_err().code,
        ErrorCode::Conflict
    );
    assert_eq!(cli.core().load_instance("sample").unwrap().mutation_rev, 2);
}

#[tokio::test]
async fn inventory_and_partial_network_changes_reach_other_subscribers() {
    let (_tmp, dispatch) = fixture(DispatchChannel::LocalHttpApi);
    let dispatch = dispatch.with_l3_approval_handler(Arc::new(AllowAllL3));
    let mut events = dispatch.core().events().subscribe();
    create(&dispatch).await;
    let event = events.try_recv().unwrap();
    assert_eq!(event.topic, crate::events::TOPIC_INVENTORY_CHANGED);
    assert_eq!(event.payload["change"], "created");
    call(
        &dispatch,
        "config.update",
        json!({"network":{"doh_enabled":true}}),
    )
    .await
    .unwrap();
    let result = call(
        &dispatch,
        "config.update",
        json!({"network":{"max_concurrency":7}}),
    )
    .await
    .unwrap();
    assert_eq!(result["network"]["doh_enabled"], true);
    assert_eq!(result["network"]["max_concurrency"], 7);
    call(
        &dispatch,
        "instance.delete",
        json!({"instance_id":"sample"}),
    )
    .await
    .unwrap();
    let mut configs = 0;
    let mut deletes = 0;
    while let Ok(event) = events.try_recv() {
        if event.topic == crate::events::TOPIC_CONFIG_CHANGED {
            configs += 1;
        } else if event.topic == crate::events::TOPIC_INVENTORY_CHANGED {
            assert_eq!(
                event.payload,
                json!({"instance_id":"sample","change":"deleted"})
            );
            deletes += 1;
        }
    }
    assert_eq!((configs, deletes), (2, 1));
}
