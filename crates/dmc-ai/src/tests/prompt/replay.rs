//! Retained history, reasoning replay and request prefix stability.

use super::*;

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

    // 回归：当前轮末尾工具批次未产出思考内容（如 deepseek-flash 跳过思考调 artifact.read）时，
    // 绝不能以纯 assistant 结尾或产生连续 assistant 消息导致 DeepSeek 返回 HTTP 400。
    let trailing_no_reasoning = [
        user("t1", "那看看香草纪元呢？"),
        reasoning("t1", "先查版本列表", false),
        reply("t1", ""),
        call("t1", "c_list", 0),
        result("t1", "c_list", 0),
        reply("t1", ""),
        call("t1", "c_art1", 0),
        result("t1", "c_art1", 0),
        reply("t1", ""),
        call("t1", "c_art2", 0),
        result("t1", "c_art2", 0),
    ];
    let built = prompt
        .messages(
            &trailing_no_reasoning,
            ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools,
            None,
            &redactor,
        )
        .unwrap();
    assert!(built.reasoning_context_reset);
    assert_eq!(built.messages.last().unwrap()["role"], "user");
    assert!(!built
        .messages
        .windows(2)
        .any(|w| w[0]["role"] == "assistant" && w[1]["role"] == "assistant"));

    // 回归：折叠批次后同轮继续产生带思考的工具批次时，自动插入单条 user 衔接，无连续 assistant。
    let mut continued = trailing_no_reasoning.to_vec();
    continued.extend([
        reasoning("t1", "拿到网盘链接，准备扫描下载目录", false),
        reply("t1", ""),
        call("t1", "c_scan", 0),
        result("t1", "c_scan", 0),
    ]);
    let built_cont = prompt
        .messages(
            &continued,
            ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools,
            None,
            &redactor,
        )
        .unwrap();
    assert_eq!(built_cont.messages.last().unwrap()["role"], "tool");
    assert!(!built_cont
        .messages
        .windows(2)
        .any(|w| w[0]["role"] == "assistant" && w[1]["role"] == "assistant"));
}

#[test]
fn dsh_cache_stability_for_plan_mode_deepseek_chat_and_effort_compaction() {
    use crate::llm::build_chat_request_with_effort;
    use crate::prompt::{resolve_reasoning_policy_with_effort, ReasoningEffort};
    use crate::HarnessMode;

    let redactor = Redactor::with_home("");
    let prompt = make_prompt(&redactor);

    // 1. deepseek-chat (Auto) must NOT force reasoning replay or reset tool batches;
    //    deepseek-flash / deepseek-v4-pro / deepseek-reasoner MUST preserve across turns;
    //    effort=Off MUST switch to Omit so disabling thinking never triggers context reset.
    let mut ds_chat = profile(ReasoningReplayPolicy::Auto);
    ds_chat.base_url = "https://api.deepseek.com/v1".into();
    ds_chat.model_id = "deepseek-chat".into();
    assert_eq!(
        resolve_reasoning_policy(&ds_chat, true),
        ResolvedReasoningPolicy::Omit
    );
    assert_eq!(
        resolve_reasoning_policy_with_effort(&ds_chat, true, ReasoningEffort::High),
        ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools
    );

    let mut ds_flash = ds_chat.clone();
    ds_flash.model_id = "deepseek-flash".into();
    assert_eq!(
        resolve_reasoning_policy(&ds_flash, true),
        ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools
    );
    assert_eq!(
        resolve_reasoning_policy_with_effort(&ds_flash, true, ReasoningEffort::Off),
        ResolvedReasoningPolicy::Omit
    );

    // 2. Plan mode persisted on UserInput guarantees byte-identical prefix across steps 1 -> 2.
    let mut events = vec![DiaryEvent::UserInput {
        turn_id: "p1".into(),
        text: "规划升级方案".into(),
        attached_run_id: None,
        mode: Some(HarnessMode::Plan),
        images: Vec::new(),
        created_at: 1,
    }];
    let step1 = build_chat_request_with_effort(
        &ds_flash,
        &prompt,
        &ChatTurn {
            session_id: "s",
            turn_id: "p1",
            diary_events: &events,
            goal_progress: None,
        },
        &redactor,
        ReasoningEffort::High,
    )
    .unwrap();
    assert_eq!(step1.body["reasoning_effort"], "high");
    assert_eq!(step1.body["thinking"]["type"], "enabled");
    let m1 = step1.body["messages"].as_array().unwrap();
    assert!(m1[2]["content"].as_str().unwrap().contains("规划只读"));

    events.extend([
        reasoning("p1", "先列出实例", false),
        call("p1", "c1", 0),
        result("p1", "c1", 0),
    ]);
    let step2 = build_chat_request_with_effort(
        &ds_flash,
        &prompt,
        &ChatTurn {
            session_id: "s",
            turn_id: "p1",
            diary_events: &events,
            goal_progress: None,
        },
        &redactor,
        ReasoningEffort::High,
    )
    .unwrap();
    let m2 = step2.body["messages"].as_array().unwrap();
    assert_eq!(
        serde_json::to_vec(&m1).unwrap(),
        serde_json::to_vec(&m2[..m1.len()]).unwrap()
    );

    // 3. Effort=Off on deepseek-flash sets thinking=disabled + reasoning_effort=none.
    let off = build_chat_request_with_effort(
        &ds_flash,
        &prompt,
        &ChatTurn {
            session_id: "s",
            turn_id: "p1",
            diary_events: &events,
            goal_progress: None,
        },
        &redactor,
        ReasoningEffort::Off,
    )
    .unwrap();
    assert_eq!(off.body["thinking"]["type"], "disabled");
    assert_eq!(off.body["reasoning_effort"], "none");

    // 4. P1-16: deepseek-reasoner cannot disable thinking in request, so Effort=Off resolves
    //    consistently to PreserveAcrossTurnsWithTools and keeps reasoning_content on tool_calls.
    let mut ds_reasoner = ds_chat.clone();
    ds_reasoner.model_id = "deepseek-reasoner".into();
    assert_eq!(
        resolve_reasoning_policy_with_effort(&ds_reasoner, true, ReasoningEffort::Off),
        ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools
    );
    let reasoner_off = build_chat_request_with_effort(
        &ds_reasoner,
        &prompt,
        &ChatTurn {
            session_id: "s",
            turn_id: "p1",
            diary_events: &events,
            goal_progress: None,
        },
        &redactor,
        ReasoningEffort::Off,
    )
    .unwrap();
    assert!(reasoner_off.body.get("thinking").is_none());
    assert!(reasoner_off.body.get("reasoning_effort").is_none());
    assert_eq!(
        reasons(reasoner_off.body["messages"].as_array().unwrap()),
        ["先列出实例"]
    );
}

#[test]
fn replay_merges_consecutive_users_fixes_null_content_and_ignores_pre_compaction_goal_and_tokens() {
    use crate::llm::UsageStats;
    use crate::runtime::{goal_progress, latest_prompt_tokens};

    let redactor = Redactor::with_home("");
    let prompt = make_prompt(&redactor);

    // 1. Consecutive UserInput + goal_progress merge via "\n\n", never emitting adjacent role=user.
    let consecutive = [user("t1", "第一句"), user("t2", "第二句")];
    let replayed = prompt
        .messages(
            &consecutive,
            ResolvedReasoningPolicy::Omit,
            Some("阶段 1"),
            &redactor,
        )
        .unwrap();
    assert!(!replayed
        .messages
        .windows(2)
        .any(|w| w[0]["role"] == "user" && w[1]["role"] == "user"));
    assert_eq!(
        replayed.messages.last().unwrap()["content"],
        "第一句\n\n第二句\n\n当前目标进度\n阶段 1"
    );

    // 2. Crash/fork after AssistantReasoning before AssistantText emits content: "" instead of null.
    let dangling_reasoning = [user("t1", "排查"), reasoning("t1", "思考了一半", false)];
    let built = prompt
        .messages(
            &dangling_reasoning,
            ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools,
            None,
            &redactor,
        )
        .unwrap();
    let last = built.messages.last().unwrap();
    assert_eq!(last["role"], "assistant");
    assert_eq!(last["content"], json!(""));
    assert_eq!(last["reasoning_content"], "思考了一半");

    // 3. goal_progress and latest_prompt_tokens MUST NOT cross Compaction boundary.
    let mut old_goal_call = call("t1", "g1", 0);
    if let DiaryEvent::ToolCall { tool_name, .. } = &mut old_goal_call {
        *tool_name = "goal.update".into();
    }
    let mut old_goal_res = result("t1", "g1", 0);
    if let DiaryEvent::ToolResult { content, .. } = &mut old_goal_res {
        *content = json!({"goal": "旧目标", "progress": "旧进度"});
    }
    let events = vec![
        user("t1", "旧问题"),
        old_goal_call,
        old_goal_res,
        DiaryEvent::AssistantText {
            finish_reason: None,
            turn_id: "t1".into(),
            text: "旧回答".into(),
            usage: Some(UsageStats {
                prompt_tokens: 99_999,
                completion_tokens: 10,
                total_tokens: 100_009,
                ..Default::default()
            }),
            created_at: 1,
        },
        user("t2", "保留问题"),
        reply("t2", "保留回答"),
        DiaryEvent::Compaction {
            summary_card: card(),
            compacted_through_seq: 3,
            created_at: 2,
        },
        user("t3", "压缩后新问题"),
    ];
    assert_eq!(goal_progress(&events), None);
    assert_eq!(latest_prompt_tokens(&events), None);

    let mut after_compaction = events;
    after_compaction.push(DiaryEvent::AssistantText {
        finish_reason: None,
        turn_id: "t3".into(),
        text: "新回答".into(),
        usage: Some(UsageStats {
            prompt_tokens: 2048,
            completion_tokens: 20,
            total_tokens: 2068,
            ..Default::default()
        }),
        created_at: 3,
    });
    assert_eq!(latest_prompt_tokens(&after_compaction), Some(2048));
}
