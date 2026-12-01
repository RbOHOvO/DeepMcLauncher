//! Exercise loop budgets, cancellation receipts, and real process loss at journal boundaries.

use std::{fs, sync::Arc, time::Duration};

use dmc_ai::{diary::FeedbackDecision, DesktopBridge};
use dmc_core::{storage::FsPaths, AppCore, CallRequest, DmcEventEnvelope};
use serde_json::{json, Value};
use tokio::{process::Command, sync::broadcast, time::timeout};
use tokio_util::sync::CancellationToken;

use crate::{
    bisect::seed_pack,
    fixture::{scope, Harness, INSTANCE},
    repair::launch,
    sse::{batch, call, done, Server},
};

pub(super) type Events = broadcast::Receiver<Arc<DmcEventEnvelope>>;

pub(super) async fn card(events: &mut Events, sid: &str) -> Value {
    timeout(Duration::from_secs(90), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.topic == "ai.feedback_requested" && event.payload["session_id"] == sid {
                return event.payload.clone();
            }
        }
    })
    .await
    .expect("expected a desktop feedback card")
}

pub(super) fn journal(h: &Harness, sid: &str) -> Vec<Value> {
    fs::read_to_string(h.root.join(format!(".dmc/sessions/{sid}.jsonl")))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn deny(h: &Harness, card: &Value) {
    let id = card["request_id"].as_str().unwrap();
    assert!(h
        .bridge
        .resolve_ai_feedback(id, FeedbackDecision::Denied, None)
        .unwrap());
}

fn rev(h: &Harness) -> u64 {
    h.core.load_instance(INSTANCE).unwrap().mutation_rev
}

fn rows<'a>(entries: &'a [Value], kind: &str) -> Vec<&'a Value> {
    entries.iter().filter(|e| e["type"] == kind).collect()
}

#[tokio::test]
async fn four_identical_failures_pause_before_a_fifth_dispatch() {
    let h = Harness::new().await;
    let server = Server::start().await;
    h.connect(&server).await;
    let sid = "repeat-failure";
    for i in 0..4 {
        let args = json!({"run_id":"absent-run"});
        server.push(batch(vec![call(0, &format!("bad-{i}"), "log.read", args)]));
    }
    let mut events = h.core.events().subscribe();
    let (out, ()) = tokio::join!(h.send(sid, "inspect missing run", "default", None), async {
        let card = card(&mut events, sid).await;
        assert_eq!(card["card"]["kind"], "circuit_breaker");
        assert!(card["card"]["card"]["extra_turns"].is_null());
        let before = journal(&h, sid);
        let results = rows(&before, "tool_result");
        assert_eq!(results.len(), 4);
        assert!(results
            .iter()
            .all(|r| r["status"] == "ERROR" && r["content"]["error"]["code"] == "NOT_FOUND"));
        assert_eq!(rows(&before, "tool_call").len(), 4);
        deny(&h, &card);
    });
    assert_eq!(out["status"]["kind"], "stopped_no_progress");
    assert_eq!(server.raw().len(), 4);
    let after = journal(&h, sid);
    assert_eq!(rows(&after, "tool_call").len(), 4);
    assert_eq!(rows(&after, "feedback_requested").len(), 1);
}

fn progress(index: usize, serial: usize) -> Value {
    call(
        index,
        &format!("step-{serial}"),
        "goal.update",
        json!({"goal":"inventory","progress":format!("checked {serial}")}),
    )
}

async fn budget(h: &Harness, server: &Server, sid: &str, counts: &[usize], admitted: usize) {
    let mut completed = 0;
    for &count in counts {
        server.push(batch(
            (0..count).map(|i| progress(i, completed + i)).collect(),
        ));
        completed += count;
    }
    server.push(done("summary at the boundary"));
    let mut events = h.core.events().subscribe();
    let (out, ()) = tokio::join!(h.send(sid, "check inventory", "default", None), async {
        let card = card(&mut events, sid).await;
        assert_eq!(card["card"]["kind"], "circuit_breaker");
        assert_eq!(card["card"]["card"]["extra_turns"], 30);
        let before = journal(h, sid);
        assert_eq!(rows(&before, "tool_call").len(), admitted);
        deny(h, &card);
    });
    assert_eq!(out["status"]["kind"], "stopped_turn_limit");
    assert_eq!(out["text"], "summary at the boundary");
    let after = journal(h, sid);
    assert_eq!(rows(&after, "tool_call").len(), admitted);
    let settled = rows(&after, "tool_result");
    assert_eq!(settled.len(), admitted);
    assert!(settled.iter().all(|r| r["status"] == "OK"));
    let req: Value = serde_json::from_slice(server.raw().last().unwrap()).unwrap();
    assert_eq!(req["tool_choice"], "none");
}

#[tokio::test]
async fn sixtieth_batch_and_oversized_last_batch_stop_at_the_call_budget() {
    let h = Harness::new().await;
    let server = Server::start().await;
    h.connect(&server).await;
    budget(&h, &server, "batch-budget", &[1; 60], 60).await;
    assert_eq!(server.raw().len(), 61);
    budget(&h, &server, "call-budget", &[30, 29, 2], 59).await;
    assert_eq!(server.raw().len(), 65);
}

fn remove(index: usize, id: &str) -> Value {
    call(
        index,
        id,
        "mod.remove",
        json!({"instance_id":INSTANCE,"rel_path":"mods/retained.jar"}),
    )
}

fn edit(index: usize, id: &str, from: &str, to: &str) -> Value {
    call(
        index,
        id,
        "workspace.edit",
        json!({"instance_id":INSTANCE,"rel_path":"config/cancel.txt","old":from,"new":to}),
    )
}

fn seed_writes(h: &Harness) {
    fs::create_dir_all(h.root.join("mods")).unwrap();
    fs::create_dir_all(h.root.join("config")).unwrap();
    crate::fixture::jar(
        &h.root.join("mods/retained.jar"),
        json!({"schemaVersion":1,"id":"retained","name":"Retained","version":"1.0.0"}),
    );
    fs::write(h.root.join("config/cancel.txt"), "before").unwrap();
}

#[tokio::test]
async fn cancel_after_first_mutation_preserves_its_receipt_and_working_undo() {
    let h = Harness::new().await;
    seed_writes(&h);
    let server = Server::start().await;
    h.connect(&server).await;
    let sid = "cancel-middle";
    let base = rev(&h);
    server.push(batch(vec![
        edit(0, "committed", "before", "after"),
        remove(1, "held"),
        edit(2, "unstarted", "after", "wrong"),
    ]));
    let mut events = h.core.events().subscribe();
    let (out, ()) = tokio::join!(h.send(sid, "edit, remove, edit", "default", None), async {
        let card = card(&mut events, sid).await;
        assert_eq!(card["card"]["card"]["tool_name"], "mod.remove");
        assert_eq!(
            fs::read(h.root.join("config/cancel.txt")).unwrap(),
            b"after"
        );
        let cancelled = h.invoke("ai.cancel", json!({"session_id":sid})).await;
        assert_eq!(cancelled["cancelled"], true);
    });
    assert_eq!(out["status"]["kind"], "cancelled");
    let after = journal(&h, sid);
    let results = rows(&after, "tool_result");
    assert_eq!(results.len(), 3);
    for ((row, call), (status, synthetic)) in results.iter().zip(rows(&after, "tool_call")).zip([
        ("OK", false),
        ("CANCELLED", true),
        ("CANCELLED", true),
    ]) {
        assert_eq!(row["call_id"], call["call_id"]);
        assert_eq!(row["status"], status);
        assert_eq!(row["synthetic"], synthetic);
    }
    assert!(h.root.join("mods/retained.jar").is_file());
    assert_eq!(rows(&after, "turn_snapshot_ref").len(), 1);
    assert_eq!(rev(&h), base + 1);
    let opened = h
        .invoke("ai.session_open", json!({"scope":scope(),"session_id":sid}))
        .await;
    assert_eq!(opened["can_undo"], true);
    h.invoke(
        "ai.undo_turn",
        json!({"scope":scope(),"session_id":sid,"instance_id":INSTANCE,"turn_id":out["turn_id"]}),
    )
    .await;
    assert_eq!(
        fs::read(h.root.join("config/cancel.txt")).unwrap(),
        b"before"
    );
    assert_eq!(rev(&h), base + 2);
}

const CHILD_CASE: &str = "DMC_TRACK3_CRASH_CASE";
const CHILD_STATUS: i32 = 73;

/// The real scheduler has flushed both calls before emitting the approval card.
/// In the second case wait for the first tool's separate *settled* signal too.
/// Kill while another card is pending, before the ordered batch projection.
#[tokio::test]
async fn interrupted_child() {
    let Ok(sid) = std::env::var(CHILD_CASE) else {
        return;
    };
    let paths = FsPaths::from_roots(
        std::env::var_os("DMC_TRACK3_APP").unwrap(),
        std::env::var_os("DMC_TRACK3_DATA").unwrap(),
    );
    let bridge = DesktopBridge::new(Arc::new(AppCore::open(paths).unwrap()));
    let mut events = bridge.core().events().subscribe();
    let entered = async {
        let mut held = false;
        let mut committed = sid == "before-dispatch";
        while !held || !committed {
            let event = events.recv().await.unwrap();
            if event.payload["session_id"] != sid {
                continue;
            }
            held |= event.topic == "ai.feedback_requested"
                && event.payload["card"]["kind"] == "approval";
            committed |= event.topic == "ai.tool_settled" && event.payload["call_index"] == 0;
        }
        std::process::exit(CHILD_STATUS);
    };
    let req = CallRequest {
        command: "ai.send_message".into(),
        params: json!({"session_id":sid,"scope":scope(),"text":"exercise crash boundary"}),
        confirm_token: None,
    };
    tokio::select! {
        result = bridge.invoke_desktop(req, CancellationToken::new()) => panic!("turn unexpectedly settled: {result:?}"),
        _ = entered => unreachable!(),
    }
}

async fn crash(h: Harness, sid: &str) -> Harness {
    let temp = h.suspend();
    let paths = crate::common::Fixture::paths(&temp);
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "recovery::interrupted_child", "--nocapture"])
        .env(CHILD_CASE, sid)
        .env("DMC_TRACK3_APP", &paths.app_dir)
        .env("DMC_TRACK3_DATA", &paths.data_root)
        .kill_on_drop(true)
        .output();
    let output = timeout(Duration::from_secs(40), child)
        .await
        .expect("child did not attain persistence boundary")
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(CHILD_STATUS),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Harness::resume(temp)
}

async fn recovered(h: &Harness, sid: &str, aliases: [&str; 2], first_committed: bool) {
    let before = journal(h, sid);
    let open = *rows(&before, "feedback_requested").last().unwrap();
    let bindings = rows(&before, "tool_batch_ids");
    assert_eq!(bindings.last().unwrap()["provider_ids"], json!(aliases));
    let calls = rows(&before, "tool_call");
    let ids = calls[calls.len() - 2..]
        .iter()
        .map(|call| call["call_id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(ids.iter().all(|id| id.starts_with("dmcj_")));
    assert_ne!(ids[0], ids[1]);
    assert!(!rows(&before, "tool_result")
        .iter()
        .any(|r| ids.iter().any(|id| r["call_id"] == *id)));
    let params = json!({"session_id":sid,"scope":scope()});
    h.invoke("ai.session_open", params.clone()).await;
    let after = journal(h, sid);
    assert_eq!(&after[..before.len()], before.as_slice());
    let appended = &after[before.len()..];
    assert_eq!(rows(appended, "tool_result").len(), 2);
    assert_eq!(appended[0]["type"], "feedback_resolved");
    assert_eq!(appended[0]["request_id"], open["request_id"]);
    assert_eq!(appended[0]["decision"], "interrupted");
    for (i, (row, id)) in appended[1..].iter().zip(ids).enumerate() {
        assert_eq!(row["type"], "tool_result");
        assert_eq!(row["call_id"], id);
        if first_committed && i == 0 {
            assert_eq!(row["status"], "OK");
            assert_eq!(row["synthetic"], false);
        } else {
            assert_eq!(row["status"], "INTERRUPTED");
            assert_eq!(row["content"]["error"]["code"], "INTERRUPTED");
            assert_eq!(row["synthetic"], true);
        }
    }
    h.invoke("ai.session_open", params).await;
    assert_eq!(journal(h, sid), after);
}

#[tokio::test]
async fn crash_after_flush_never_replays_either_formal_write() {
    let h = Harness::new().await;
    seed_writes(&h);
    let server = Server::start().await;
    h.connect(&server).await;
    let sid = "before-dispatch";
    let base = rev(&h);
    let original = fs::read(h.root.join("mods/retained.jar")).unwrap();
    server.push(batch(vec![
        remove(0, "blocked"),
        edit(1, "queued", "before", "wrong"),
    ]));
    let h = crash(h, sid).await;
    recovered(&h, sid, ["blocked", "queued"], false).await;
    assert_eq!(server.raw().len(), 1);
    assert_eq!(
        fs::read(h.root.join("mods/retained.jar")).unwrap(),
        original
    );
    assert_eq!(
        fs::read(h.root.join("config/cancel.txt")).unwrap(),
        b"before"
    );
    assert_eq!(rev(&h), base);
}

#[tokio::test]
async fn crash_after_committed_mask_renames_preserves_the_unsettled_campaign() {
    let h = Harness::new().await;
    seed_pack(&h).await;
    let server = Server::start().await;
    h.connect(&server).await;
    let sid = "after-rename";
    let args = json!({"instance_id":INSTANCE});
    let created = h.tool(&server, sid, "branch", "instance.clone", args).await;
    let clone = created["clone_id"].as_str().unwrap();
    let baseline = launch(&h, &server, sid, "baseline", clone).await;
    let config_before = h.core.config_snapshot().await;
    let start = json!({"action":"start","clone_id":clone,"baseline_run_id":baseline});
    let change = json!({"command":"config.set_mirror_enabled","params":{"mirror_id":"bmclapi","enabled":false}});
    server.push(batch(vec![
        call(0, "renamed", "mod.bisect", start),
        call(1, "blocked", "launcher.invoke", change),
    ]));
    let h = crash(h, sid).await;
    let state = h.core.bisect_status(clone).await.unwrap();
    let trial = state.current_trial.as_ref().unwrap();
    assert!(!trial.disabled_paths.is_empty());
    let root = h.clone_root(clone);
    for name in &trial.disabled_paths {
        assert!(root.join(format!("{name}.disabled")).is_file());
    }
    let campaign_file = root.join(".dmc/bisect.json");
    let before = fs::read(&campaign_file).unwrap();
    let request_count = server.raw().len();
    recovered(&h, sid, ["renamed", "blocked"], true).await;
    assert_eq!(fs::read(&campaign_file).unwrap(), before);
    assert_eq!(server.raw().len(), request_count);
    assert_eq!(
        h.core.config_snapshot().await.mirrors.bmclapi.enabled,
        config_before.mirrors.bmclapi.enabled
    );
    let args = json!({"clone_id":clone,"action":"status"});
    let view = h.tool(&server, sid, "resumed", "mod.bisect", args).await;
    assert_eq!(view["campaign_id"], json!(state.campaign_id));
    assert_eq!(view["revision"], state.revision);
    assert_eq!(view["current_trial"]["trial_id"], trial.trial_id);
    let reset = h.tool(&server,sid,"reset","mod.bisect",json!({"clone_id":clone,"action":"reset","campaign_id":state.campaign_id,"expected_revision":state.revision})).await;
    assert_eq!(reset["phase"], "idle");
    assert!(!campaign_file.exists());
    assert!(trial
        .disabled_paths
        .iter()
        .all(|p| h.clone_root(clone).join(p).is_file()));
}

#[tokio::test]
async fn crash_with_an_open_approval_recovers_the_committed_write_and_undo() {
    let h = Harness::new().await;
    seed_writes(&h);
    let server = Server::start().await;
    h.connect(&server).await;
    let sid = "after-formal-write";
    server.push(batch(vec![
        edit(0, "edited", "before", "after"),
        remove(1, "waiting"),
    ]));
    let h = crash(h, sid).await;
    recovered(&h, sid, ["edited", "waiting"], true).await;
    let opened = h
        .invoke("ai.session_open", json!({"scope":scope(),"session_id":sid}))
        .await;
    assert_eq!(opened["can_undo"], true);
    let anchor = &opened["latest_turn_snapshot_ref"];
    h.invoke("ai.undo_turn", json!({"scope":scope(),"session_id":sid,"instance_id":INSTANCE,"turn_id":anchor["turn_id"]})).await;
    assert_eq!(
        fs::read(h.root.join("config/cancel.txt")).unwrap(),
        b"before"
    );
}
