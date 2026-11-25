//! 验证冻结工具、提示拼装、思考回放和压缩熔断。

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
        ["artifact_id", "limit_lines", "offset_line"]
    );
    assert_eq!(
        artifact["function"]["parameters"]["additionalProperties"],
        false
    );
    assert_eq!(array.len(), 20);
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
        result("two", "c", 1),
        result("two", "b", 0),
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

#[test]
fn compaction_is_closed_keeps_four_turns_and_replays_six_field_card() {
    let mut events = Vec::new();
    for turn in ["1", "2", "3", "4", "5"] {
        events.push(user(turn, turn));
        events.push(reply(turn, turn));
    }
    events.push(call("5", "x", 0));
    assert!(!is_closed_tool_boundary(&events));
    assert!(build_compaction_plan(&events, card(), KEEP_RECENT_USER_TURNS).is_err());
    events.push(result("5", "x", 0));
    assert!(is_closed_tool_boundary(&events));
    let summary = card();
    let checkpoint = build_compaction_plan(&events, summary.clone(), KEEP_RECENT_USER_TURNS)
        .unwrap()
        .unwrap();
    assert!(matches!(&checkpoint, DiaryEvent::Compaction {
        compacted_through_seq: 1, summary_card, ..
    } if summary_card == &summary));
    let encoded = serde_json::to_value(&summary).unwrap();
    assert_eq!(encoded.as_object().unwrap().len(), 6);
    let mut missing = encoded.as_object().unwrap().clone();
    missing.remove("active_clone");
    assert!(
        serde_json::from_value::<crate::compaction::WorkingMemoryCard>(Value::Object(missing))
            .is_err()
    );
    events.push(checkpoint);
    assert!(
        build_compaction_plan(&events, card(), KEEP_RECENT_USER_TURNS)
            .unwrap()
            .is_none()
    );
    events.push(user("6", "6"));
    assert!(matches!(
        build_compaction_plan(&events, card(), KEEP_RECENT_USER_TURNS).unwrap(),
        Some(DiaryEvent::Compaction {
            compacted_through_seq: 3,
            ..
        })
    ));
    let redactor = Redactor::with_home("");
    let prompt = make_prompt(&redactor);
    let messages = prompt
        .messages(&events, ResolvedReasoningPolicy::Omit, None, &redactor)
        .unwrap()
        .messages;
    assert!(messages[2]["content"]
        .as_str()
        .unwrap()
        .contains("tried_and_failed"));
    let kept: Vec<_> = messages
        .iter()
        .filter(|message| message["role"] == "user")
        .map(|message| message["content"].as_str().unwrap())
        .collect();
    assert_eq!(kept, ["2", "3", "4", "5", "6"]);
    events.push(result("5", "x", 0));
    assert!(!is_closed_tool_boundary(&events));
    assert!(!should_compact(77, 100));
    assert!(should_compact(78, 100));
    assert!(!should_compact(usize::MAX, 0));
}

#[test]
fn loop_guard_soft_stops_at_sixty_extends_thirty_and_stops_on_four_equal_failures() {
    let mut guard = LoopGuard::default();
    for _ in 0..59 {
        assert_eq!(guard.record_tool_turn(None), None);
    }
    assert_eq!(
        guard.record_tool_turn(None),
        Some(LoopStopReason::SoftTurnLimit)
    );
    guard.grant_extra_turns(30);
    assert_eq!(guard.stop_reason(), None);
    for _ in 0..29 {
        assert_eq!(guard.record_tool_turn(None), None);
    }
    assert_eq!(
        guard.record_tool_turn(None),
        Some(LoopStopReason::SoftTurnLimit)
    );

    let mut guard = LoopGuard::default();
    let failure = ToolFailure::new(
        "mod.install",
        json!({"b": 2, "a": {"y": 1, "x": true}}),
        "INCOMPATIBLE",
    )
    .unwrap();
    assert_eq!(guard.record_tool_turn(Some(failure.clone())), None);
    assert_eq!(guard.record_tool_turn(None), None);
    for _ in 0..3 {
        assert_eq!(guard.record_tool_turn(Some(failure.clone())), None);
    }
    let equal = ToolFailure::new(
        "mod.install",
        json!({"a": {"x": true, "y": 1}, "b": 2}),
        "INCOMPATIBLE",
    )
    .unwrap();
    assert_eq!(
        guard.record_tool_turn(Some(equal)),
        Some(LoopStopReason::NoProgressEarlyStop)
    );
}

#[test]
fn reused_call_id_echoed_placeholders_no_double_user_and_mixed_batch_early_stop() {
    use crate::llm_sse::StreamToolCall;
    use crate::runtime::{batch_failure, goal_progress};

    let redactor = Redactor::with_home("/Users/alice");
    redactor.register("secret", "sk-real-secret-999");
    let prompt = make_prompt(&redactor);

    // R2-01: Local providers reusing "call_0" across multiple steps of the same turn_id.
    let goal_call = |step_goal: &str, step_prog: &str| {
        (
            DiaryEvent::ToolCall {
                turn_id: "t1".into(),
                call_id: "call_0".into(),
                call_index: 0,
                tool_name: "goal.update".into(),
                arguments: json!({"goal": step_goal, "progress": step_prog}),
                created_at: 1,
            },
            DiaryEvent::ToolResult {
                turn_id: "t1".into(),
                call_id: "call_0".into(),
                call_index: 0,
                status: ToolResultStatus::Ok,
                synthetic: false,
                content: json!({"goal": step_goal, "progress": step_prog}),
                artifact_id: None,
                created_at: 1,
            },
        )
    };
    let (g1_c, g1_r) = goal_call("修崩溃", "1/2");
    let (g2_c, g2_r) = goal_call("修崩溃", "2/2");
    let multi_step = vec![
        user("t1", "排查崩溃"),
        reasoning(
            "t1",
            "正在查看 <USER_HOME>/logs/latest.log 与 <REDACTED:secret>",
            false,
        ),
        g1_c,
        g1_r,
        reasoning("t1", "继续第二步", false),
        g2_c,
        g2_r,
        reply("t1", "已完成"),
    ];
    assert!(is_closed_tool_boundary(&multi_step));
    assert_eq!(
        goal_progress(&multi_step).as_deref(),
        Some(r#"{"goal":"修崩溃","progress":"2/2"}"#)
    );

    // R2-02 (Part 1): Echoed <USER_HOME> / <REDACTED:...> without real secret MUST NOT reset context.
    let built = build_chat_request(
        &profile(ReasoningReplayPolicy::Auto),
        &prompt,
        &ChatTurn {
            session_id: "s",
            turn_id: "t1",
            diary_events: &multi_step,
            goal_progress: Some("2/2"),
        },
        &redactor,
    )
    .unwrap();
    assert!(!built.reasoning_context_reset);
    let msgs = built.body["messages"].as_array().unwrap();
    assert_eq!(reasons(msgs).len(), 2);
    assert!(msgs[2..].iter().all(|m| m["role"] != "system"));

    // 脱敏复位后只回放一次实际玩家输入，并独立追加当前目标。
    let reset_then_user = [
        user("t1", "第一轮问题"),
        reasoning("t1", "泄露 sk-real-secret-999", false),
        reply("t1", "第一轮回答"),
        user("t2", "第二轮跟进"),
    ];
    let after_reset = prompt
        .messages(
            &reset_then_user,
            ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools,
            Some("进行中"),
            &redactor,
        )
        .unwrap();
    assert!(after_reset.reasoning_context_reset);
    assert_eq!(
        after_reset
            .messages
            .iter()
            .filter(|m| m["content"] == "第二轮跟进")
            .count(),
        1
    );
    assert_eq!(after_reset.messages.last().unwrap()["role"], "user");
    assert_eq!(
        after_reset.messages.last().unwrap()["content"],
        "当前目标进度\n进行中"
    );

    // B2-01: Mixed batch [goal.update(Ok), mod.install(Error)] still triggers 4-turn early stop.
    let mixed_calls = [
        StreamToolCall {
            index: 0,
            id: "c0".into(),
            name: "goal__update".into(),
            arguments: json!({"goal": "装模组", "progress": "重试"}),
        },
        StreamToolCall {
            index: 1,
            id: "c1".into(),
            name: "mod__install".into(),
            arguments: json!({"instance_id": "inst-a", "provider": "modrinth", "project_id": "sodium", "version_id": "bad"}),
        },
    ];
    let mixed_results = [
        result("t", "c0", 0),
        DiaryEvent::ToolResult {
            turn_id: "t".into(),
            call_id: "c1".into(),
            call_index: 1,
            status: ToolResultStatus::Error,
            synthetic: false,
            content: json!({"artifact_id": "art_1", "error": {"code": "NOT_FOUND"}}),
            artifact_id: Some("art_1".into()),
            created_at: 1,
        },
    ];
    let mut guard = LoopGuard::default();
    for step in 1..=4 {
        let f = batch_failure(&mixed_calls, &mixed_results).unwrap();
        assert!(f.is_some());
        let stop = guard.record_tool_turn(f);
        assert_eq!(
            stop,
            (step == 4).then_some(LoopStopReason::NoProgressEarlyStop)
        );
    }
}

#[test]
fn goal_and_array_results_remain_an_exact_prefix_in_later_steps() {
    let redactor = Redactor::with_home("");
    let prompt = make_prompt(&redactor);
    let mut goal_call = call("turn", "goal", 0);
    if let DiaryEvent::ToolCall { tool_name, .. } = &mut goal_call {
        *tool_name = "goal.update".into();
    }
    let mut goal_result = result("turn", "goal", 0);
    let progress = json!({"goal": "检查模组", "progress": "1/2"});
    if let DiaryEvent::ToolResult { content, .. } = &mut goal_result {
        *content = progress.clone();
    }
    let mut events = vec![
        user("turn", "检查模组"),
        reply("turn", ""),
        goal_call,
        goal_result,
    ];
    let build = |events: &[DiaryEvent]| {
        prompt
            .messages(
                events,
                ResolvedReasoningPolicy::Omit,
                Some(&progress.to_string()),
                &redactor,
            )
            .unwrap()
            .messages
    };
    let first = build(&events);
    let mut list_call = call("turn", "list", 0);
    if let DiaryEvent::ToolCall { tool_name, .. } = &mut list_call {
        *tool_name = "mod.list".into();
    }
    let mut list_result = result("turn", "list", 0);
    if let DiaryEvent::ToolResult { content, .. } = &mut list_result {
        *content = json!([{"name":"demo"}]);
    }
    events.extend([reply("turn", ""), list_call, list_result]);
    let second = build(&events);
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&second[..first.len()]).unwrap()
    );
    assert_eq!(second.last().unwrap()["content"], r#"[{"name":"demo"}]"#);
    events.extend([
        reply("turn", ""),
        call("turn", "other", 0),
        result("turn", "other", 0),
    ]);
    let third = build(&events);
    assert_eq!(
        serde_json::to_vec(&second).unwrap(),
        serde_json::to_vec(&third[..second.len()]).unwrap()
    );
}

#[test]
fn strict_reasoning_replay_summarizes_incompatible_tool_batches() {
    let redactor = Redactor::with_home("");
    let secret = "sensitive-replay-token";
    redactor.register("test", secret);
    let prompt = make_prompt(&redactor);
    let mut old_result = result("old", "old_call", 0);
    if let DiaryEvent::ToolResult { content, .. } = &mut old_result {
        *content = json!({"found": format!("旧步骤发现 {secret}")});
    }
    let events = [
        user("old", "旧问题"),
        reply("old", "旧回答"),
        call("old", "old_call", 0),
        old_result,
        user("current", "新问题"),
        reasoning("current", "新模型思考", false),
        reply("current", ""),
        call("current", "current_call", 0),
        result("current", "current_call", 0),
    ];
    let strict = prompt
        .messages(
            &events,
            ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools,
            None,
            &redactor,
        )
        .unwrap();
    assert!(strict.reasoning_context_reset);
    let tool_batches: Vec<_> = strict
        .messages
        .iter()
        .filter(|m| m["tool_calls"].is_array())
        .collect();
    assert_eq!(tool_batches.len(), 1);
    assert_eq!(tool_batches[0]["reasoning_content"], "新模型思考");
    assert!(strict
        .messages
        .iter()
        .any(|m| m["content"].as_str().is_some_and(|s| {
            s.contains("此前工具批次摘要") && s.contains("旧步骤发现") && s.contains("<REDACTED:")
        })));
    assert!(!serde_json::to_string(&strict.messages)
        .unwrap()
        .contains(secret));
}

#[test]
fn repeated_failure_with_noop_mod_toggle_hits_early_stop() {
    use crate::compaction::{LoopGuard, LoopStopReason};
    use crate::llm_sse::StreamToolCall;
    use crate::runtime::batch_failure;

    let calls = [
        StreamToolCall {
            index: 0,
            id: "failed".into(),
            name: "mod__install".into(),
            arguments: json!({"project_id":"bad"}),
        },
        StreamToolCall {
            index: 1,
            id: "noop".into(),
            name: "mod__toggle".into(),
            arguments: json!({"rel_path":"mods/demo.jar","enabled":true}),
        },
    ];
    let mut failed = result("turn", "failed", 0);
    if let DiaryEvent::ToolResult {
        status, content, ..
    } = &mut failed
    {
        *status = ToolResultStatus::Error;
        *content = json!({"error":{"code":"NOT_FOUND"}});
    }
    for noop_content in [
        json!({"changed":false}),
        json!({"mutation_rev":8,"changed_paths":[]}),
    ] {
        let mut noop = result("turn", "noop", 1);
        if let DiaryEvent::ToolResult { content, .. } = &mut noop {
            *content = noop_content;
        }
        let results = [failed.clone(), noop];
        let mut guard = LoopGuard::default();
        for i in 1..=4 {
            assert_eq!(
                guard.record_tool_turn(batch_failure(&calls, &results).unwrap()),
                (i == 4).then_some(LoopStopReason::NoProgressEarlyStop)
            );
        }
    }
}
