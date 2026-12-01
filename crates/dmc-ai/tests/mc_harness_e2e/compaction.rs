//! Check authoritative repair memory, replay boundaries and frozen wire bytes after restart.

use std::collections::VecDeque;

use dmc_ai::{
    compaction::{build_compaction_plan, WorkingMemoryCard},
    diary::{DiaryEvent, FeedbackDecision},
};
use dmc_core::ErrorCode;
use serde_json::{json, Value};

use crate::{
    bisect::seed_pack,
    fixture::{scope, Harness, API_KEY, INSTANCE},
    recovery::{card, journal},
    repair::launch,
    sse::{batch, call, done, layer1, Server},
};

const SID: &str = "compact-repair";
const MODEL_PROSE: &str = "Fixture summary from the compactor";
const INVENTED: &str = "clone_invented_by_summary";

fn invented_summary() -> Value {
    json!({
        "current_instance":"wrong_instance", "active_clone":INVENTED, "active_runs":["wrong_run"],
        "core_problem_and_inspection":MODEL_PROSE, "tried_and_failed":[], "next_plan":"Check validated trials"
    })
}

async fn branch(h: &Harness, server: &Server, id: &str) -> String {
    let args = json!({"instance_id":INSTANCE});
    let created = h.tool(server, SID, id, "instance.clone", args).await;
    created["clone_id"].as_str().unwrap().to_owned()
}

async fn bisect(h: &Harness, server: &Server, id: &str, args: Value) -> Value {
    h.tool(server, SID, id, "mod.bisect", args).await
}

fn ordered_tool_batches(req: &Value) {
    let mut pending = VecDeque::new();
    for msg in req["messages"].as_array().unwrap() {
        if msg["role"] == "tool" {
            assert_eq!(pending.pop_front(), msg["tool_call_id"].as_str());
        } else {
            assert!(
                pending.is_empty(),
                "intervening message in an open tool batch"
            );
        }
        if let Some(calls) = msg["tool_calls"].as_array() {
            assert_eq!(msg["role"], "assistant");
            assert!(msg["reasoning_content"]
                .as_str()
                .is_some_and(|s| !s.is_empty()));
            pending.extend(calls.iter().map(|c| c["id"].as_str().unwrap()));
        }
    }
    assert!(pending.is_empty());
}

fn live_pointer(req: &Value, clone: &str, state: &Value) {
    let text = req["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .filter_map(|m| m["content"].as_str())
        .find(|s| s.contains("当前分支已核实的副本"))
        .expect("host repair progress missing from wire request");
    let encoded = text.lines().last().unwrap();
    let entries: Vec<Value> = serde_json::from_str(encoded).unwrap();
    assert_eq!(
        entries.len(),
        1,
        "the discarded clone must leave the live ledger"
    );
    assert_eq!(entries[0]["clone_id"], clone);
    let pointer = &entries[0]["bisect"];
    assert_eq!(pointer["revision"], state["revision"]);
    assert_eq!(pointer["trial_id"], state["current_trial"]["trial_id"]);
    assert_eq!(pointer["campaign_id"], state["campaign_id"]);
}

#[tokio::test]
async fn compaction_keeps_failed_evidence_and_actual_campaign_through_reopen_and_preset() {
    let h = Harness::new().await;
    seed_pack(&h).await;
    let server = Server::start().await;
    h.connect(&server).await;
    let live = branch(&h, &server, "live").await;
    let retired = branch(&h, &server, "retired").await;
    h.tool(
        &server,
        SID,
        "retire",
        "instance.discard_clone",
        json!({"clone_id":retired}),
    )
    .await;
    assert!(!h.clone_root(&retired).exists());
    let baseline = launch(&h, &server, SID, "baseline", &live).await;
    // Pin the known culprit as a positive control so this campaign's first real trial reproduces.
    let start = json!({"clone_id":live,"action":"start","baseline_run_id":baseline,"pin_paths":["mods/culprit.jar"]});
    let state = bisect(&h, &server, "start", start).await;
    let trial = state["current_trial"]["trial_id"].as_str().unwrap();
    let run = launch(&h, &server, SID, "positive", &live).await;
    let record = json!({"action":"record","clone_id":live,"campaign_id":state["campaign_id"],
        "expected_revision":state["revision"],"trial_id":trial,"trial_run_id":run});
    let advanced = bisect(&h, &server, "record", record).await;
    assert_eq!(advanced["receipt"]["outcome"], "reproduced");
    assert!(advanced["current_trial"]["trial_id"].is_string());
    let error = h
        .tool(
            &server,
            SID,
            "missing",
            "log.read",
            json!({"run_id":"intentionally-absent"}),
        )
        .await;
    assert_eq!(error["error"]["code"], "NOT_FOUND");

    let mut reasoning_batch = batch(vec![
        call(0, "inventory", "instance.list", json!({})),
        call(
            1,
            "campaign",
            "mod.bisect",
            json!({"clone_id":live,"action":"status"}),
        ),
    ]);
    reasoning_batch["reasoning_content"] =
        json!("Compare both replies in order before proceeding.");
    server.push(reasoning_batch);
    server.push(done("paired"));
    h.send(SID, "collect paired results", "default", None).await;
    // Four subsequent user turns make the reproducing receipt old enough to be summarized.
    for index in 0..4 {
        server.with_usage(done("noted"), if index == 3 { 52_000 } else { 128 });
        h.send(SID, &format!("keep note {index}"), "default", None)
            .await;
        assert!(server.last()["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["reasoning_content"] == "Compare both replies in order before proceeding."));
    }

    server.push(done(&invented_summary().to_string()));
    server.push(done("compacted"));
    let compacted = h.send(SID, "compact and continue", "default", None).await;
    assert_eq!(compacted["text"], "compacted");
    let records = journal(&h, SID);
    let checkpoints: Vec<_> = records
        .iter()
        .filter(|r| r["type"] == "compaction")
        .collect();
    assert_eq!(checkpoints.len(), 1);
    let checkpoint = checkpoints[0];
    let card = &checkpoint["summary_card"];
    assert_eq!(card["core_problem_and_inspection"], MODEL_PROSE);
    assert_eq!(card["current_instance"], INSTANCE);
    assert_eq!(card["active_clone"], live);
    assert_eq!(card["active_runs"], json!([]));
    let failures: Vec<Value> = card["tried_and_failed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| serde_json::from_str(s.as_str().unwrap()).unwrap())
        .collect();
    assert!(failures
        .iter()
        .any(|f| f["tool"] == "log.read" && f["outcome_code"] == "NOT_FOUND"));
    assert!(failures.iter().any(|f| f["tool"] == "mod.bisect"
        && f["outcome_code"] == "reproduced"
        && f["clone_id"] == live
        && f["run_id"] == run
        && f["trial_id"] == trial
        && f["evidence_signature"]
            .as_str()
            .is_some_and(|s| !s.is_empty())));
    let first_kept = checkpoint["compacted_through_seq"].as_u64().unwrap() as usize + 1;
    assert_eq!(records[first_kept]["type"], "user_input");
    assert_eq!(
        records[first_kept..]
            .iter()
            .filter(|r| r["type"] == "user_input")
            .count(),
        4
    );
    let replay = server.last();
    live_pointer(&replay, &live, &advanced);
    assert!(!replay.to_string().contains(INVENTED));

    let h = h.reopen();
    server.push(done("resumed"));
    h.send(SID, "/perf", "default", Some("builtin.perf")).await;
    let reopened = server.last();
    live_pointer(&reopened, &live, &advanced);
    assert!(reopened.to_string().contains(MODEL_PROSE));
    let raw = server.raw();
    let digest = layer1(&raw[0]);
    let mut compaction_requests = 0;
    for body in raw {
        assert_eq!(layer1(&body), digest);
        let req: Value = serde_json::from_slice(&body).unwrap();
        ordered_tool_batches(&req);
        if req["stream"] == false {
            assert_eq!(req["tool_choice"], "none");
            compaction_requests += 1;
        }
    }
    assert_eq!(compaction_requests, 1);
}

#[tokio::test]
async fn sensitive_reasoning_restarts_with_safe_summary_and_an_ordered_new_turn() {
    let h = Harness::new().await;
    let server = Server::start().await;
    h.connect(&server).await;
    let sid = "reasoning-reset";
    let mut step = batch(vec![call(0, "safe-step", "instance.list", json!({}))]);
    step["reasoning_content"] = json!("remember previous cross-turn reasoning");
    server.push(step);
    server.push(done("first turn closed"));
    h.send(sid, "look around", "default", None).await;
    let mut step = batch(vec![call(0, "unsafe-step", "instance.list", json!({}))]);
    step["reasoning_content"] = json!(format!("synthetic credential {API_KEY}"));
    server.push(step);
    server.push(done("safe continuation"));
    h.send(sid, "continue after reset", "default", None).await;
    let raw = server.raw();
    assert_eq!(raw.len(), 4);
    let previous: Value = serde_json::from_slice(&raw[2]).unwrap();
    assert!(previous["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["reasoning_content"] == "remember previous cross-turn reasoning"));
    let reset = server.last();
    let msgs = reset["messages"].as_array().unwrap();
    assert!(msgs.iter().any(|m| m["role"] == "system"
        && m["content"]
            .as_str()
            .is_some_and(|s| s.contains("思考内容已脱敏") && s.contains("instance__list"))));
    assert!(msgs
        .iter()
        .any(|m| m["role"] == "user" && m["content"] == "continue after reset"));
    assert!(!msgs.iter().any(|m| m["tool_calls"].is_array()
        || m["role"] == "tool"
        || m.get("reasoning_content").is_some()));
    assert!(raw
        .iter()
        .all(|body| !body.windows(API_KEY.len()).any(|s| s == API_KEY.as_bytes())));
    ordered_tool_batches(&reset);
    let diary = journal(&h, sid);
    assert!(diary.iter().any(|r| r["type"] == "assistant_reasoning"
        && r["redacted"] == true
        && r["reasoning_content"]
            .as_str()
            .unwrap()
            .contains("<REDACTED:")));
}

#[tokio::test]
async fn high_water_compaction_waits_for_live_batch_and_desktop_feedback() {
    let h = Harness::new().await;
    let server = Server::start().await;
    h.connect(&server).await;
    let sid = "compaction-barrier";
    for i in 0..4 {
        server.push(done("noted"));
        h.send(sid, &format!("anchor {i}"), "default", None).await;
    }
    let args = json!({"command":"config.set_mirror_enabled","params":{"mirror_id":"bmclapi","enabled":false}});
    server.with_usage(
        batch(vec![call(0, "gated", "launcher.invoke", args)]),
        52_000,
    );
    server.push(done(&invented_summary().to_string()));
    server.push(done("compacted after approval"));
    let mut events = h.core.events().subscribe();
    let (turn, ()) = tokio::join!(h.send(sid, "change mirror", "default", None), async {
        let request = card(&mut events, sid).await;
        assert_eq!(request["card"]["kind"], "approval");
        let records = journal(&h, sid);
        assert_eq!(records.last().unwrap()["type"], "feedback_requested");
        let sequence: Vec<DiaryEvent> = records
            .into_iter()
            .map(|r| serde_json::from_value(r).unwrap())
            .collect();
        let memory: WorkingMemoryCard = serde_json::from_value(invented_summary()).unwrap();
        assert!(build_compaction_plan(&sequence[..sequence.len() - 1], memory, 4).is_err());
        let result = h
            .try_invoke(
                "ai.session_compact",
                json!({"scope":scope(),"session_id":sid}),
            )
            .await
            .unwrap_err();
        assert_eq!(result.code, ErrorCode::InstanceBusy);
        assert_eq!(server.raw().len(), 5);
        assert!(h
            .bridge
            .resolve_ai_feedback(
                request["request_id"].as_str().unwrap(),
                FeedbackDecision::Approved,
                None
            )
            .unwrap());
    });
    assert_eq!(turn["text"], "compacted after approval");
    let records = journal(&h, sid);
    let idx = |kind: &str| records.iter().position(|r| r["type"] == kind).unwrap();
    assert!(
        idx("feedback_resolved") < idx("tool_result") && idx("tool_result") < idx("compaction")
    );
    assert_eq!(records[idx("tool_result")]["status"], "OK");
}

#[tokio::test]
async fn offline_unresolved_feedback_alone_blocks_checkpoint() {
    let h = Harness::new().await;
    let sid = "card-without-tools";
    let wb = h.bridge.workbench();
    let sc = serde_json::from_value(scope()).unwrap();
    let mut session = wb.open_or_create_session(&sc, sid).unwrap();
    for i in 1..=5 {
        session
            .diary
            .append(&DiaryEvent::UserInput {
                turn_id: format!("turn-{i}"),
                text: format!("prepare blueprint step {i}"),
                attached_run_id: None,
                mode: None,
                images: vec![],
                created_at: i,
            })
            .unwrap();
    }
    let blueprint = dmc_ai::cards::BlueprintCard {
        title: "Repair plan".into(),
        mc_version: "1.21.1".into(),
        loader: "Fabric".into(),
        steps: vec!["Review diagnosis".into()],
    };
    let mut events = h.core.events().subscribe();
    let cancel = tokio_util::sync::CancellationToken::new();
    let (reply, ()) = tokio::join!(
        wb.confirm_blueprint(&mut session, "turn-5", blueprint, cancel),
        async {
            let pending = card(&mut events, sid).await;
            assert_eq!(pending["card"]["kind"], "blueprint");
            let entries: Vec<DiaryEvent> = journal(&h, sid)
                .into_iter()
                .map(|r| serde_json::from_value(r).unwrap())
                .collect();
            assert!(dmc_ai::compaction::is_closed_tool_boundary(&entries));
            let memory: WorkingMemoryCard = serde_json::from_value(invented_summary()).unwrap();
            let err = build_compaction_plan(&entries, memory, 4).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams);
            let id = pending["request_id"].as_str().unwrap();
            assert!(h
                .bridge
                .resolve_ai_feedback(id, FeedbackDecision::Approved, None)
                .unwrap());
        }
    );
    assert_eq!(reply.unwrap().decision, FeedbackDecision::Approved);
    drop(session);
    let result = h
        .invoke(
            "ai.session_compact",
            json!({"scope":scope(),"session_id":sid}),
        )
        .await;
    assert_eq!(result["compacted"], true);
    assert_eq!(journal(&h, sid).last().unwrap()["type"], "compaction");
}
