//! Regression cases for trusted clone provenance, failed observations and loop budgets.

use super::*;
use crate::compaction::{is_closed_tool_boundary, LoopGuard, LoopStopReason};
use crate::diary::{ForkOrigin, SessionScope};
use crate::llm_sse::StreamToolCall;
use crate::runtime::memory::batch_failure;

fn pair(name: &str, args: Value, content: Value) -> [DiaryEvent; 2] {
    [
        DiaryEvent::ToolCall {
            turn_id: "turn".into(),
            call_id: "call".into(),
            call_index: 0,
            tool_name: name.into(),
            arguments: args,
            created_at: 0,
        },
        DiaryEvent::ToolResult {
            turn_id: "turn".into(),
            call_id: "call".into(),
            call_index: 0,
            status: ToolResultStatus::Ok,
            synthetic: false,
            content,
            artifact_id: None,
            created_at: 0,
        },
    ]
}

fn create(id: &str) -> [DiaryEvent; 2] {
    pair(
        "instance.clone",
        json!({"instance_id":"pack"}),
        json!({"clone_id":id,"source_instance_id":"pack"}),
    )
}

#[test]
fn only_closed_local_creations_authorize_a_clone() {
    let mut events = vec![DiaryEvent::SessionMeta {
        session_id: "fork".into(),
        scope: SessionScope::Global,
        created_at: 0,
        mcp_tools: None,
        forked_from: Some(ForkOrigin {
            session_id: "parent".into(),
            from_seq: 2,
        }),
    }];
    events.extend(create("inherited"));
    events.extend(create("a"));
    events.extend(create("b"));
    events.extend(pair(
        "instance.discard_clone",
        json!({"clone_id":"b"}),
        Value::Null,
    ));
    events.extend(pair(
        "workspace.read",
        json!({}),
        json!({"clone_id":"made_up","source_instance_id":"pack"}),
    ));
    let [call, _] = create("open");
    events.push(call);
    assert_eq!(
        branch_clones(&events),
        BTreeMap::from([("a".into(), "pack".into())])
    );
    assert_eq!(
        RepairFacts::from_closed_events(&events)
            .focus(Some("pack"))
            .as_deref(),
        Some("a")
    );
}

#[test]
fn settlement_must_ascend_and_an_open_batch_grants_nothing() {
    let [call_a, result_a] = create("a");
    let [mut call_b, mut result_b] = create("b");
    if let DiaryEvent::ToolCall {
        call_id,
        call_index,
        ..
    } = &mut call_b
    {
        *call_id = "second".into();
        *call_index = 1;
    }
    if let DiaryEvent::ToolResult {
        call_id,
        call_index,
        ..
    } = &mut result_b
    {
        *call_id = "second".into();
        *call_index = 1;
    }
    let mut events = vec![call_a, call_b, result_b];
    assert!(branch_clones(&events).is_empty());
    events.push(result_a);
    assert!(!is_closed_tool_boundary(&events));
    assert!(branch_clones(&events).is_empty());
    events.swap(2, 3);
    assert!(is_closed_tool_boundary(&events));
    assert_eq!(branch_clones(&events).len(), 2);
}

#[test]
fn successful_reproductions_and_campaign_pointer_survive_compaction() {
    let mut events = Vec::from(create("owned"));
    let args = json!({"clone_id":"owned","action":"record","trial_id":"old","trial_run_id":"run"});
    let view = json!({"clone_id":"owned","campaign_id":"campaign","revision":7,"phase":"awaiting_trial",
        "current_trial":{"trial_id":"next"},"remaining_count":3,
        "receipt":{"outcome":"reproduced","observation":{"evidence_signature":"sig"}}});
    events.extend(pair("mod.bisect", args.clone(), view.clone()));
    events.extend(pair("mod.bisect", args, view));
    let facts = RepairFacts::from_closed_events(&events);
    assert_eq!(facts.failures.len(), 1);
    let failure = &facts.failures[0];
    assert_eq!(failure.trial_id.as_deref(), Some("old"));
    assert_eq!(failure.run_id.as_deref(), Some("run"));
    assert_eq!(failure.outcome_code, "reproduced");
    assert_eq!(failure.evidence_signature.as_deref(), Some("sig"));
    assert_eq!(failure.args_digest.len(), 64);
    let pointer = &facts.campaigns["owned"];
    assert_eq!(pointer.trial_id.as_deref(), Some("next"));
    assert_eq!(pointer.remaining_count, 3);
    events.extend(pair(
        "mod.bisect",
        json!({"clone_id":"owned","action":"reset"}),
        json!({"phase":"idle"}),
    ));
    assert!(RepairFacts::from_closed_events(&events)
        .campaigns
        .is_empty());
}

#[test]
fn call_budget_refuses_a_whole_batch_before_accounting_and_can_be_extended() {
    let mut guard = LoopGuard::default();
    assert!(guard.admits(59));
    assert_eq!(guard.record_batch(59, None), None);
    assert!(!guard.admits(2));
    assert!(guard.admits(1));
    assert_eq!(
        guard.record_batch(1, None),
        Some(LoopStopReason::SoftTurnLimit)
    );
    guard.grant_extra_turns(30);
    assert!(guard.admits(30));
    assert!(!guard.admits(31));
}

#[test]
fn repeated_observations_at_same_revision_ignore_different_run_ids() {
    let mut guard = LoopGuard::default();
    for i in 1..=4 {
        let args = json!({"action":"record","campaign_id":"c","expected_revision":3,"trial_run_id": format!("run_{i}")});
        let call = StreamToolCall {
            id: "call".into(),
            index: 0,
            name: "mod__bisect".into(),
            arguments: args.clone(),
        };
        let [_, result] = pair(
            "mod.bisect",
            args,
            json!({"revision":3,"changed":true,"campaign_id":"c"}),
        );
        let failure = batch_failure(&[call], &[result]).unwrap();
        assert_eq!(
            guard.record_tool_turn(failure),
            (i == 4).then_some(LoopStopReason::NoProgressEarlyStop)
        );
    }
}

#[test]
fn model_compaction_can_only_edit_diagnosis_and_plan() {
    use crate::compaction::WorkingMemoryCard;
    let temp = tempfile::tempdir().unwrap();
    let core = AppCore::open(dmc_core::storage::FsPaths::from_roots(
        temp.path().join("app"),
        temp.path().join("data"),
    ))
    .unwrap();
    let mut card = WorkingMemoryCard {
        current_instance: Some("pack".into()),
        active_clone: Some("real".into()),
        active_runs: vec!["run".into()],
        core_problem_and_inspection: String::new(),
        tried_and_failed: vec!["old failure".into()],
        next_plan: String::new(),
    };
    let model = WorkingMemoryCard {
        current_instance: None,
        active_clone: Some("invented".into()),
        active_runs: vec![],
        tried_and_failed: vec![],
        core_problem_and_inspection: "diagnosis".into(),
        next_plan: "plan".into(),
    };
    super::super::compaction_llm::merge_prose(&core, &mut card, model);
    assert_eq!(card.active_clone.as_deref(), Some("real"));
    assert_eq!(card.current_instance.as_deref(), Some("pack"));
    assert_eq!(card.active_runs, ["run"]);
    assert_eq!(card.tried_and_failed, ["old failure"]);
    assert_eq!(card.core_problem_and_inspection, "diagnosis");
    assert_eq!(card.next_plan, "plan");
}

#[tokio::test]
async fn live_tail_only_advertises_existing_owned_clones() {
    let temp = tempfile::tempdir().unwrap();
    let core = AppCore::open(dmc_core::storage::FsPaths::from_roots(
        temp.path().join("app"),
        temp.path().join("data"),
    ))
    .unwrap();
    core.create_instance(&crate::tests::instance("pack"))
        .await
        .unwrap();
    let clone = core.create_instance_clone("pack").await.unwrap();
    let mut events = Vec::from(create(&clone.clone_id));
    events.extend(create("missing_clone"));
    let facts = RepairFacts::from_closed_events(&events);
    let tail = facts.live_tail(&core, "session").await.unwrap();
    assert!(tail.contains(&clone.clone_id));
    assert!(!tail.contains("missing_clone"));
    core.discard_instance_clone(&clone.clone_id).await.unwrap();
    assert!(!facts
        .live_tail(&core, "session")
        .await
        .unwrap()
        .contains(&clone.clone_id));
}

#[test]
fn incremental_facts_apply_each_closed_batch_once_and_revoke_on_corrupt_append() {
    let mut events = Vec::from(create("one"));
    let mut facts = RepairFacts::from_closed_events(&events);
    let [call, result] = create("two");
    events.push(call);
    facts.refresh(&events);
    assert_eq!(facts.clones.len(), 1);
    events.push(result.clone());
    facts.refresh(&events);
    facts.refresh(&events);
    assert_eq!(facts.clones.len(), 2);
    events.push(result);
    facts.refresh(&events);
    assert!(facts.clones.is_empty());
    events.extend(create("three"));
    facts.refresh(&events);
    assert!(facts.clones.is_empty());
}

#[test]
fn a_duplicate_id_or_index_invalidates_a_fully_settled_batch() {
    for (id, index) in [("call", 1), ("different", 0)] {
        let [first_call, first_result] = create("first");
        let [mut second_call, mut second_result] = create("second");
        for event in [&mut second_call, &mut second_result] {
            match event {
                DiaryEvent::ToolCall {
                    call_id,
                    call_index,
                    ..
                }
                | DiaryEvent::ToolResult {
                    call_id,
                    call_index,
                    ..
                } => {
                    *call_id = id.to_owned();
                    *call_index = index;
                }
                _ => unreachable!(),
            }
        }
        let mut events = Vec::from(create("prior"));
        events.extend([first_call, second_call, first_result, second_result]);
        assert!(!is_closed_tool_boundary(&events));
        assert!(branch_clones(&events).is_empty());
    }
}

#[test]
fn changed_verified_prefix_rebuilds_clone_ownership_at_the_same_length() {
    let mut facts = RepairFacts::from_closed_events(&create("old"));
    facts.refresh_verified(&create("new"), 1);
    assert_eq!(facts.clones, vec![("new".to_owned(), "pack".to_owned())]);
}

#[test]
fn reordered_failing_tools_stop_at_round_four() {
    let mut calls: Vec<_> = ["a", "b"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| StreamToolCall {
            index,
            id: name.into(),
            name: name.into(),
            arguments: json!({}),
        })
        .collect();
    let mut results: Vec<_> = calls
        .iter()
        .map(|call| DiaryEvent::ToolResult {
            turn_id: "t".into(),
            call_index: 0,
            call_id: call.id.clone(),
            status: ToolResultStatus::Error,
            content: json!({"error":{"code":call.name}}),
            synthetic: false,
            created_at: 0,
            artifact_id: None,
        })
        .collect();
    let mut guard = LoopGuard::default();
    for round in 1..=4 {
        let failure = batch_failure(&calls, &results).unwrap();
        assert_eq!(
            guard.record_batch(2, failure),
            (round == 4).then_some(LoopStopReason::NoProgressEarlyStop)
        );
        calls.reverse();
        results.reverse();
    }
}
