//! 验证预编码工具与不可变定义绑定，校验结论只对当前客户端的脱敏词典有效。

use super::*;
use crate::prompt::HostSummary;
use crate::tools::FrozenTools;

#[test]
fn prepared_tools_use_trusted_bytes_and_check_each_clients_dictionary() {
    let clean = Redactor::with_home("");
    let changed = Redactor::with_home("");
    clean.register("test", "irrelevant-test-needle");
    changed.register("test", "instance__list");
    assert_eq!(clean.revision(), changed.revision());

    // 公开字节句柄供调用方读取，替换外部持有的句柄不能改写实际发送的工具表。
    let mut tools = FrozenTools::build_default();
    tools.tools_json = b"[]".as_slice().into();
    let host = HostSummary {
        os: "test".into(),
        chip: "test".into(),
        memory_mib: 1,
    };
    let prompt = Prompt::new(tools, &host, None, None, &clean).unwrap();
    let profile = serde_json::from_value(json!({
        "id": "profile", "name": "offline", "model_id": "model",
        "base_url": "https://example.invalid/v1", "cred_key": "test-key"
    }))
    .unwrap();
    let turn = ChatTurn {
        session_id: "session",
        turn_id: "turn",
        diary_events: &[],
        goal_progress: None,
    };
    let client = LlmClient::new(clean, Default::default()).unwrap();
    let encoded = client
        .prepare_step(&profile, None, &prompt, &turn, false)
        .unwrap();
    let body: Value = serde_json::from_str(encoded.encoded()).unwrap();
    assert_eq!(&body["tools"], prompt.tools_value());
    assert!(body["tools"].as_array().unwrap().len() > 1);

    let other = LlmClient::new(changed, Default::default()).unwrap();
    assert!(other
        .ready_step(
            &profile,
            None,
            &prompt,
            &turn,
            false,
            ReasoningEffort::Auto,
            Some(encoded)
        )
        .is_err());
}

#[test]
fn cached_snapshot_is_bound_to_immutable_content_client_and_revision() {
    let redactor = Redactor::with_home("");
    let client = LlmClient::new(redactor.clone(), Default::default()).unwrap();
    let other = Redactor::with_home("");
    let separate = LlmClient::new(other.clone(), Default::default()).unwrap();
    let credential = r#"private\"note"#;
    redactor.register("key", "unrelated-personal-data");
    other.register("key", credential);
    let prompt = Prompt::from_frozen(FrozenTools::build_default(), &json!({"note": credential}));
    let profile = serde_json::from_value(json!({
        "id":"profile", "name":"test", "base_url":"https://example.invalid/v1",
        "model_id":"model", "cred_key":"test-key"
    }))
    .unwrap();
    let turn = ChatTurn {
        session_id: "s",
        turn_id: "t",
        diary_events: &[],
        goal_progress: None,
    };
    let snapshot = |client: &LlmClient, prompt: &Prompt| {
        let step = client
            .prepare_step(&profile, None, prompt, &turn, false)
            .unwrap();
        let body: Value = serde_json::from_str(step.encoded()).unwrap();
        let content = body["messages"][1]["content"].as_str().unwrap();
        let (_, payload) = content.split_once('\n').unwrap();
        serde_json::from_str::<Value>(payload).unwrap()
    };
    let raw = snapshot(&client, &prompt);
    assert_eq!(raw, json!({"note": credential}));
    assert_eq!(raw, snapshot(&client, &prompt.clone()));
    assert_eq!(redactor.revision(), other.revision());
    let masked = snapshot(&separate, &prompt);
    assert_eq!(masked, json!({"note": "<REDACTED:key>"}));
    redactor.register("key", credential);
    assert_eq!(masked, snapshot(&client, &prompt));

    let modified = prompt
        .clone()
        .with_extra_context([("extra".to_owned(), json!("new field"))].into(), &redactor)
        .unwrap();
    assert_eq!(snapshot(&client, &modified)["extra"], "new field");
    assert_eq!(masked, snapshot(&client, &prompt));
    // A newly registered match in the immutable system message must block even on a warm client.
    redactor.register("test", "全能启动器与排错助手");
    assert!(client
        .prepare_step(&profile, None, &prompt, &turn, false)
        .is_err());
}

#[test]
fn summary_instruction_join_is_redacted_on_the_complete_message() {
    let redactor = Redactor::with_home("");
    redactor.register("test", "boundary\n\nmarker");
    let prompt = Prompt::from_frozen(FrozenTools::build_default(), &json!({}));
    let profile = serde_json::from_value(json!({
        "id":"profile", "name":"test", "base_url":"https://example.invalid/v1",
        "model_id":"model", "cred_key":"test-key"
    }))
    .unwrap();
    let events = [crate::diary::DiaryEvent::UserInput {
        turn_id: "t".into(),
        text: "boundary".into(),
        attached_run_id: None,
        mode: None,
        images: Vec::new(),
        created_at: 0,
    }];
    let turn = ChatTurn {
        session_id: "s",
        turn_id: "t",
        diary_events: &events,
        goal_progress: None,
    };
    let encoded = build_compaction_request(
        &profile,
        &prompt,
        &turn,
        &redactor,
        ReasoningEffort::Auto,
        "marker",
    )
    .unwrap();
    let body: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(body["messages"][2]["content"], "<REDACTED:test>");
}
