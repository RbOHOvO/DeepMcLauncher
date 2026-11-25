//! 离线核对实际传输字节、正常步骤的缓冲区复用与凭据变更失效。

use super::*;
use crate::compaction::{build_compaction_plan, WorkingMemoryCard};
use crate::diary::DiaryEvent;
use crate::prompt::HostSummary;
use crate::tools::FrozenTools;

fn fixture(redactor: &Redactor) -> (LlmClient, AiProfileMeta, Prompt) {
    let client = LlmClient::new(redactor.clone(), Default::default()).unwrap();
    let profile = serde_json::from_value(json!({
        "id":"profile", "name":"test", "base_url":"https://example.invalid/v1",
        "model_id":"model", "cred_key":"test-key"
    }))
    .unwrap();
    let prompt = Prompt::new(
        FrozenTools::build_default(),
        &HostSummary {
            os: "test".into(),
            chip: "test".into(),
            memory_mib: 1,
        },
        None,
        None,
        redactor,
    )
    .unwrap();
    (client, profile, prompt)
}

fn user(text: &str) -> DiaryEvent {
    DiaryEvent::UserInput {
        turn_id: text.into(),
        text: text.into(),
        attached_run_id: None,
        created_at: 0,
    }
}

#[test]
fn prepared_bytes_match_normal_compacted_and_summary_requests() {
    let redactor = Redactor::with_home("");
    let (client, profile, prompt) = fixture(&redactor);
    let mut events: Vec<_> = ["旧轮", "第 2 轮", "第 3 轮", "第 4 轮", "第 5 轮"]
        .into_iter()
        .map(user)
        .collect();
    let turn = ChatTurn {
        session_id: "s",
        turn_id: "t",
        diary_events: &events,
        goal_progress: Some("当前目标"),
    };
    let original = client
        .prepare_step(&profile, None, &prompt, &turn, false)
        .unwrap();
    let allocation = original.encoded.as_ptr();
    let expected = build_chat_request(&profile, &prompt, &turn, &redactor)
        .unwrap()
        .body
        .to_string();
    let normal = client
        .ready_step(&profile, None, &prompt, &turn, false, Some(original))
        .unwrap();
    assert_eq!(normal.encoded.as_ptr(), allocation);
    assert_eq!(normal.encoded, expected);
    let (ascii, non_ascii): (Vec<_>, Vec<_>) = expected.chars().partition(char::is_ascii);
    assert_eq!(
        normal.input_tokens(),
        ascii.len().div_ceil(4) + non_ascii.len()
    );

    let card = WorkingMemoryCard {
        current_instance: None,
        active_clone: None,
        active_runs: vec![],
        core_problem_and_inspection: "合并摘要".into(),
        tried_and_failed: vec![],
        next_plan: "复核".into(),
    };
    events.push(build_compaction_plan(&events, card, 4).unwrap().unwrap());
    let turn = ChatTurn {
        session_id: "s",
        turn_id: "t",
        diary_events: &events,
        goal_progress: Some("当前目标"),
    };
    let compacted = client
        .ready_step(&profile, None, &prompt, &turn, false, None)
        .unwrap();
    let expected = build_chat_request(&profile, &prompt, &turn, &redactor)
        .unwrap()
        .body;
    assert_eq!(
        compacted.encoded.as_bytes(),
        serde_json::to_vec(&expected).unwrap()
    );
    assert!(!compacted.encoded.contains("旧轮"));
    assert!(compacted.encoded.contains("合并摘要"));

    let summary_turn = ChatTurn {
        goal_progress: Some("仅总结已提交项"),
        ..turn
    };
    let summary = client
        .ready_step(
            &profile,
            None,
            &prompt,
            &summary_turn,
            true,
            Some(compacted),
        )
        .unwrap();
    let mut expected = build_chat_request(&profile, &prompt, &summary_turn, &redactor)
        .unwrap()
        .body;
    expected["tool_choice"] = json!("none");
    assert_eq!(
        summary.encoded.as_bytes(),
        serde_json::to_vec(&expected).unwrap()
    );
    assert!(summary.encoded.contains("仅总结已提交项"));
}

#[test]
fn prepared_step_registers_key_and_rebuilds_on_new_secret() {
    let redactor = Redactor::with_home("");
    let (client, profile, prompt) = fixture(&redactor);
    let key = RedactedSecret::new("active-key-secret");
    let events = [user("active-key-secret and newly-registered-secret")];
    let turn = ChatTurn {
        session_id: "s",
        turn_id: "t",
        diary_events: &events,
        goal_progress: None,
    };
    let step = client
        .prepare_step(&profile, Some(&key), &prompt, &turn, false)
        .unwrap();
    assert!(!step.encoded.contains("active-key-secret"));
    assert!(step.encoded.contains("<REDACTED:api_key>"));
    assert!(step.encoded.contains("newly-registered-secret"));
    redactor.register("test", "newly-registered-secret");
    let refreshed = client
        .ready_step(&profile, Some(&key), &prompt, &turn, false, Some(step))
        .unwrap();
    assert!(!refreshed.encoded.contains("newly-registered-secret"));
    assert!(refreshed.encoded.contains("<REDACTED:test>"));
    assert_eq!(refreshed.revision, redactor.revision());

    // 如果新秘密命中静态协议，旧字节及改写后的工具均不能发送。
    redactor.register("test", "instance__list");
    assert!(client
        .ready_step(&profile, Some(&key), &prompt, &turn, false, Some(refreshed))
        .is_err());
}
