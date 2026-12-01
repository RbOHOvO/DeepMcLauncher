//! 验证冻结工具、提示拼装、思考回放和压缩熔断。

mod loop_guard;
mod providers;
mod replay;

use dmc_core::security::Redactor;
use dmc_core::ReasoningReplayPolicy;
use serde_json::{json, Value};

use super::{call, card, instance, profile, reasoning, reply, result, user};
use crate::compaction::{
    build_compaction_plan, is_closed_tool_boundary, should_compact, LoopGuard, LoopStopReason,
    ToolFailure, KEEP_RECENT_USER_TURNS,
};
use crate::diary::{DiaryEvent, ToolResultStatus};
use crate::llm::{build_chat_request, ChatTurn};
use crate::prompt::{resolve_reasoning_policy, HostSummary, Prompt, ResolvedReasoningPolicy};
use crate::tools::{decode_tool_name, encode_tool_name, FrozenTools};

pub(super) fn make_prompt(redactor: &Redactor) -> Prompt {
    let mut initial = instance("inst-a");
    initial.account.override_account_id = "account-private-ref".into();
    initial.hooks.pre_launch = "private shell command".into();
    initial.runtime.java_path = "private-java-location".into();
    initial.runtime.extra_jvm_args = vec!["private-jvm-args".into()];
    Prompt::new(
        FrozenTools::build_default(),
        &HostSummary {
            os: "macOS".into(),
            chip: "arm64".into(),
            memory_mib: 16 * 1024,
        },
        Some(&initial),
        Some("# 整合包目标"),
        redactor,
    )
    .unwrap()
}

fn reasons(messages: &[Value]) -> Vec<&str> {
    messages
        .iter()
        .filter_map(|message| message["reasoning_content"].as_str())
        .collect()
}

#[test]
fn frozen_tools_and_prefix_remain_byte_identical() {
    let redactor = Redactor::with_home("");
    let first = make_prompt(&redactor);
    let second = Prompt::new(
        FrozenTools::build_default(),
        &HostSummary {
            os: "Windows".into(),
            chip: "x86_64".into(),
            memory_mib: 64 * 1024,
        },
        None,
        None,
        &redactor,
    )
    .unwrap();
    use sha2::{Digest, Sha256};
    assert_eq!(
        hex::encode(Sha256::digest(first.layer1_prefix_bytes())),
        "dee8d2bb1064d6c8a37a308fa9de7954e7c166ca5ff4da6886e33253dbe755ff"
    );
    assert_eq!(first.layer1_prefix_bytes(), second.layer1_prefix_bytes());
    assert_eq!(first.tools_json(), second.tools_json());
    let tools = FrozenTools::build_default();
    let array: Vec<Value> = serde_json::from_slice(&tools.tools_json).unwrap();
    let artifact = array
        .iter()
        .find(|tool| tool["function"]["name"] == "artifact__read")
        .unwrap();
    assert_eq!(
        artifact["function"]["parameters"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["artifact_id", "limit_lines", "offset_line", "query"]
    );
    assert_eq!(
        artifact["function"]["parameters"]["additionalProperties"],
        false
    );
    assert_eq!(array.len(), 35);
    let emitted_names: Vec<_> = array
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert!(emitted_names.windows(2).all(|pair| pair[0] < pair[1]));
    for (command, encoded) in &tools.cmd_to_tool {
        assert_eq!(encode_tool_name(command), *encoded);
        assert_eq!(decode_tool_name(encoded).as_ref(), Some(command));
        assert_eq!(&tools.tool_to_cmd[encoded], command);
        assert!(encoded
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
    }
    assert_eq!(
        decode_tool_name("instance__clone").as_deref(),
        Some("instance.clone")
    );
    assert!(decode_tool_name("instance.clone").is_none());
    let built = first
        .messages(&[], ResolvedReasoningPolicy::Omit, None, &redactor)
        .unwrap();
    let context = built.messages[1]["content"].as_str().unwrap();
    assert!(
        context.contains("macOS") && context.contains("16384") && context.contains("整合包目标")
    );
    for forbidden in [
        "account-private-ref",
        "private shell command",
        "private-java-location",
        "private-jvm-args",
    ] {
        assert!(!context.contains(forbidden));
    }
}

#[test]
fn reasoning_policies_preserve_cross_turn_current_turn_or_no_reasoning() {
    use ReasoningReplayPolicy as Configured;
    use ResolvedReasoningPolicy as Resolved;
    let redactor = Redactor::with_home("");
    let prompt = make_prompt(&redactor);
    let history = [
        user("one", "first goal"),
        reasoning("one", "old thinking", false),
        call("one", "a", 0),
        result("one", "a", 0),
        reply("one", "old answer"),
        user("two", "new goal"),
        reasoning("two", "current thinking", false),
        call("two", "b", 0),
        call("two", "c", 1),
        result("two", "b", 0),
        result("two", "c", 1),
    ];
    let auto = resolve_reasoning_policy(&profile(Configured::Auto), true);
    assert_eq!(auto, Resolved::PreserveAcrossTurnsWithTools);
    assert_eq!(
        resolve_reasoning_policy(&profile(Configured::Auto), false),
        Resolved::Omit
    );
    let mut openai = profile(Configured::Auto);
    openai.model_id = "gpt-4.1".into();
    assert_eq!(resolve_reasoning_policy(&openai, true), Resolved::Omit);
    for (policy, expected) in [
        (auto, vec!["old thinking", "current thinking"]),
        (
            resolve_reasoning_policy(&profile(Configured::CurrentUserTurnOnly), true),
            vec!["current thinking"],
        ),
        (
            resolve_reasoning_policy(&profile(Configured::Omit), true),
            vec![],
        ),
    ] {
        let messages = prompt
            .messages(&history, policy, Some("9/10"), &redactor)
            .unwrap();
        assert!(!messages.reasoning_context_reset);
        assert_eq!(reasons(&messages.messages), expected);
        let n = messages.messages.len();
        assert_eq!(
            messages.messages[n - 4]["tool_calls"][0]["function"]["name"],
            "instance__list"
        );
        assert_eq!(messages.messages[n - 3]["tool_call_id"], "b");
        assert_eq!(messages.messages[n - 2]["tool_call_id"], "c");
        assert_eq!(messages.messages[n - 1]["role"], "user");
        assert_eq!(messages.messages[n - 1]["content"], "当前目标进度\n9/10");
        assert!(messages.messages[2..]
            .iter()
            .all(|msg| msg["role"] != "system"));
    }
}

#[test]
fn redacted_reasoning_resets_context_without_sending_original_or_rewritten_thought() {
    let redactor = Redactor::with_home("");
    let secret = r#"fake"key\fragment"#;
    redactor.register("secret", secret);
    let prompt = make_prompt(&redactor);
    for (thought, flagged) in [
        (secret, false),
        ("<REDACTED:secret>", true),
        ("marked by storage", true),
    ] {
        let history = [
            user("old", "older goal"),
            reasoning("old", thought, flagged),
            call("old", "a", 0),
            result("old", "a", 0),
            user("new", secret),
            reasoning("new", "kept", false),
            reply("new", "safe reply"),
        ];
        let request = build_chat_request(
            &profile(ReasoningReplayPolicy::Auto),
            &prompt,
            &ChatTurn {
                session_id: "s",
                turn_id: "new",
                diary_events: &history,
                goal_progress: None,
            },
            &redactor,
        )
        .unwrap();
        assert!(request.reasoning_context_reset);
        let messages = request.body["messages"].as_array().unwrap();
        assert_eq!(reasons(messages), ["kept"]);
        let encoded = request.body.to_string();
        assert!(encoded.contains("安全摘要") && encoded.contains("<REDACTED:secret>"));
        assert!(!encoded.contains("marked by storage") && !encoded.contains("tool_call_id"));
        assert!(!encoded.contains("fragment"));
    }
}

#[test]
fn outgoing_redaction_runs_before_serializing_nested_json_and_preserves_history() {
    let redactor = Redactor::with_home(r"C:\Users\张三");
    let prompt = make_prompt(&redactor);
    let secret = r#"some"escaped\secret"#;
    redactor.register("secret", secret);
    let mut tool_call = call("a", "tool", 0);
    if let DiaryEvent::ToolCall { arguments, .. } = &mut tool_call {
        *arguments = json!({"nested": [{ (secret): secret }]});
    }
    let mut tool_result = result("a", "tool", 0);
    if let DiaryEvent::ToolResult { content, .. } = &mut tool_result {
        *content = json!({"path": r"C:\Users\张三\config", "value": secret});
    }
    let history = [user("a", "search"), tool_call, tool_result];
    let request = build_chat_request(
        &profile(ReasoningReplayPolicy::Omit),
        &prompt,
        &ChatTurn {
            session_id: "s",
            turn_id: "a",
            diary_events: &history,
            goal_progress: None,
        },
        &redactor,
    )
    .unwrap();
    let messages = request.body["messages"].as_array().unwrap();
    let arguments = messages[3]["tool_calls"][0]["function"]["arguments"]
        .as_str()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(arguments).unwrap(),
        json!({"nested":[{"<REDACTED:secret>":"<REDACTED:secret>"}]})
    );
    let result = messages[4]["content"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(result).unwrap()["path"],
        r"<USER_HOME>\config"
    );
    assert!(serde_json::to_string(&history).unwrap().contains("escaped"));
}
