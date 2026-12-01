//! Closed checkpoint boundaries and repeated-failure accounting.

use super::*;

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
    assert!(!after_reset
        .messages
        .windows(2)
        .any(|w| w[0]["role"] == "user" && w[1]["role"] == "user"));
    assert_eq!(
        after_reset
            .messages
            .iter()
            .filter(|m| m["content"]
                .as_str()
                .is_some_and(|s| s.contains("第二轮跟进")))
            .count(),
        1
    );
    assert_eq!(after_reset.messages.last().unwrap()["role"], "user");
    assert_eq!(
        after_reset.messages.last().unwrap()["content"],
        "第二轮跟进\n\n当前目标进度\n进行中"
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
