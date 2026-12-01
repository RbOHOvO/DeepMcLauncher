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
        mode: None,
        images: Vec::new(),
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
        .ready_step(
            &profile,
            None,
            &prompt,
            &turn,
            false,
            ReasoningEffort::Auto,
            Some(original),
        )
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
        .ready_step(
            &profile,
            None,
            &prompt,
            &turn,
            false,
            ReasoningEffort::Auto,
            None,
        )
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
            ReasoningEffort::Auto,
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
        .ready_step(
            &profile,
            Some(&key),
            &prompt,
            &turn,
            false,
            ReasoningEffort::Auto,
            Some(step),
        )
        .unwrap();
    assert!(!refreshed.encoded.contains("newly-registered-secret"));
    assert!(refreshed.encoded.contains("<REDACTED:test>"));
    assert_eq!(refreshed.revision, redactor.revision());

    // 如果新秘密命中静态协议，旧字节及改写后的工具均不能发送。
    redactor.register("test", "instance__list");
    assert!(client
        .ready_step(
            &profile,
            Some(&key),
            &prompt,
            &turn,
            false,
            ReasoningEffort::Auto,
            Some(refreshed),
        )
        .is_err());
}

#[test]
fn dsh_compaction_request_replays_exact_prefix_tools_and_reasoning_effort() {
    let redactor = Redactor::with_home("");
    let (_, mut profile, prompt) = fixture(&redactor);
    profile.base_url = "https://api.deepseek.com/v1".into();
    profile.model_id = "deepseek-flash".into();
    let events = [user("排查模组冲突")];
    let turn = ChatTurn {
        session_id: "s",
        turn_id: "t",
        diary_events: &events,
        goal_progress: None,
    };
    let live =
        build_chat_request_with_effort(&profile, &prompt, &turn, &redactor, ReasoningEffort::High)
            .unwrap()
            .body;
    let compact_raw = build_compaction_request(
        &profile,
        &prompt,
        &turn,
        &redactor,
        ReasoningEffort::High,
        "总结 6 字段记忆卡",
    )
    .unwrap();
    let compact: Value = serde_json::from_str(&compact_raw).unwrap();
    assert_eq!(compact["model"], live["model"]);
    assert_eq!(compact["tools"], live["tools"]);
    assert_eq!(compact["reasoning_effort"], live["reasoning_effort"]);
    assert_eq!(compact["thinking"], live["thinking"]);
    let live_msgs = live["messages"].as_array().unwrap();
    let compact_msgs = compact["messages"].as_array().unwrap();
    // Trailing user message merges compaction instruction via "\n\n" to avoid consecutive user roles.
    assert_eq!(compact_msgs.len(), live_msgs.len());
    assert_eq!(
        serde_json::to_vec(&live_msgs[..live_msgs.len() - 1]).unwrap(),
        serde_json::to_vec(&compact_msgs[..live_msgs.len() - 1]).unwrap()
    );
    assert_eq!(
        compact_msgs.last().unwrap()["content"],
        "排查模组冲突\n\n总结 6 字段记忆卡"
    );
    assert_eq!(compact["stream"], false);
    assert_eq!(compact["tool_choice"], "none");
    assert_eq!(compact["max_tokens"], 4096);
}

#[test]
fn provider_compat_effort_and_compaction_token_fields_match_model_capabilities() {
    let redactor = Redactor::with_home("");
    let (_, mut profile, prompt) = fixture(&redactor);
    let events = [
        user("第一问"),
        DiaryEvent::AssistantText {
            finish_reason: None,
            turn_id: "第一问".into(),
            text: "第一答".into(),
            usage: None,
            created_at: 1,
        },
    ];
    let turn = ChatTurn {
        session_id: "s",
        turn_id: "t",
        diary_events: &events,
        goal_progress: None,
    };

    // 1. Non-reasoning non-DeepSeek models MUST NEVER receive reasoning_effort or thinking.
    for (url, model) in [
        ("https://api.openai.com/v1", "gpt-4.1"),
        ("https://api.openai.com/v1", "gpt-4o"),
        ("https://openrouter.ai/api/v1", "meta-llama/llama-3.3-70b"),
        ("https://openrouter.ai/api/v1", "qwen/qwen2.5-72b-instruct"),
        ("https://openrouter.ai/api/v1", "deepseek/deepseek-chat"),
        ("http://127.0.0.1:11434/v1", "deepseek-r1:14b"),
    ] {
        profile.base_url = url.into();
        profile.model_id = model.into();
        let req = build_chat_request_with_effort(
            &profile,
            &prompt,
            &turn,
            &redactor,
            ReasoningEffort::Max,
        )
        .unwrap()
        .body;
        assert!(req.get("thinking").is_none(), "{url} {model} got thinking");
        assert!(
            req.get("reasoning_effort").is_none(),
            "{url} {model} got reasoning_effort"
        );
    }

    // 2. OpenAI o1/o3/o4/gpt-5: reasoning_effort maps Max->high (no thinking), compaction uses max_completion_tokens=4096.
    for model in ["o1", "o3-mini", "o4-mini", "gpt-5", "openai/gpt-5-mini"] {
        profile.base_url = "https://api.openai.com/v1".into();
        profile.model_id = model.into();
        let live = build_chat_request_with_effort(
            &profile,
            &prompt,
            &turn,
            &redactor,
            ReasoningEffort::Max,
        )
        .unwrap()
        .body;
        assert_eq!(live["reasoning_effort"], "high", "{model}");
        assert!(live.get("thinking").is_none(), "{model}");

        let compact: Value = serde_json::from_str(
            &build_compaction_request(
                &profile,
                &prompt,
                &turn,
                &redactor,
                ReasoningEffort::Auto,
                "总结记忆卡",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(compact["max_completion_tokens"], 4096, "{model}");
        assert!(compact.get("max_tokens").is_none(), "{model}");
        // Trailing message was assistant -> compaction appends a new user message.
        let msgs = compact["messages"].as_array().unwrap();
        assert_eq!(msgs.last().unwrap()["role"], "user");
        assert_eq!(msgs.last().unwrap()["content"], "总结记忆卡");
        assert!(!msgs
            .windows(2)
            .any(|w| w[0]["role"] == "user" && w[1]["role"] == "user"));
    }

    // 3. Gemini 2.5 / Claude thinking on non-DeepSeek: reasoning_effort allowed (Max->high), no DeepSeek thinking field.
    for model in ["gemini-2.5-pro", "claude-3.7-sonnet-thinking"] {
        profile.base_url = "https://openrouter.ai/api/v1".into();
        profile.model_id = model.into();
        let req = build_chat_request_with_effort(
            &profile,
            &prompt,
            &turn,
            &redactor,
            ReasoningEffort::Max,
        )
        .unwrap()
        .body;
        assert_eq!(req["reasoning_effort"], "high", "{model}");
        assert!(req.get("thinking").is_none(), "{model}");
    }

    // 4. Standard non-thinking model compaction uses max_tokens=1536; deepseek-v3-thinking uses 4096.
    profile.base_url = "https://api.openai.com/v1".into();
    profile.model_id = "gpt-4o".into();
    let gpt4o_compact: Value = serde_json::from_str(
        &build_compaction_request(
            &profile,
            &prompt,
            &turn,
            &redactor,
            ReasoningEffort::Auto,
            "总结",
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(gpt4o_compact["max_tokens"], 1536);

    profile.base_url = "https://api.deepseek.com/v1".into();
    profile.model_id = "deepseek-v3.2-thinking".into();
    let ds_think_compact: Value = serde_json::from_str(
        &build_compaction_request(
            &profile,
            &prompt,
            &turn,
            &redactor,
            ReasoningEffort::Auto,
            "总结",
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(ds_think_compact["max_tokens"], 4096);
}

#[test]
fn compaction_reserves_its_output_budget_before_contacting_provider() {
    let redactor = Redactor::with_home("");
    let (_, mut profile, prompt) = fixture(&redactor);
    let events = [user("第一个玩家轮次")];
    let turn = ChatTurn {
        session_id: "s",
        turn_id: "t",
        diary_events: &events,
        goal_progress: None,
    };
    profile.context_window = 1536;
    let effort = ReasoningEffort::Off;
    let req = build_compaction_request(&profile, &prompt, &turn, &redactor, effort, "摘要");
    assert_eq!(req.unwrap_err().code, dmc_core::ErrorCode::InvalidParams);
}

#[test]
fn final_prepared_step_rejects_an_uncompactable_turn_including_output_reservation() {
    let redactor = Redactor::with_home("");
    let (client, mut profile, prompt) = fixture(&redactor);
    let events = [user(&"当前消息".repeat(6000))];
    let turn = ChatTurn {
        session_id: "s",
        turn_id: "t",
        diary_events: &events,
        goal_progress: None,
    };
    let step = client
        .prepare_step(&profile, None, &prompt, &turn, false)
        .unwrap();
    profile.context_window = step.input_tokens() as u32 + 1;
    let err = client
        .ready_step(
            &profile,
            None,
            &prompt,
            &turn,
            false,
            ReasoningEffort::Auto,
            Some(step),
        )
        .err()
        .unwrap();
    assert_eq!(err.code, dmc_core::ErrorCode::InvalidParams);
    assert!(err.message.contains("缩短消息"));
}
