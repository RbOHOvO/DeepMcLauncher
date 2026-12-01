//! Exercise Plan, repair ownership and both desktop approval channels under competing writes.

use std::{fs, sync::Arc, time::Duration};

use dmc_ai::{
    desktop_bridge::{TOPIC_AI_FEEDBACK_REQUESTED, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED},
    diary::FeedbackDecision,
};
use dmc_core::{events::DmcEventEnvelope, L3Decision};
use serde_json::{json, Value};
use tokio::sync::broadcast::Receiver;

use crate::{
    fixture::{Harness, INSTANCE},
    sse::{batch, call, done, result, Server},
};

const SID: &str = "governance";
const FILE: &str = "config/fixture.txt";

async fn card(rx: &mut Receiver<Arc<DmcEventEnvelope>>, expected: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let event = rx.recv().await.unwrap();
            if matches!(
                event.topic.as_str(),
                TOPIC_AI_FEEDBACK_REQUESTED | TOPIC_DESKTOP_L3_APPROVAL_REQUESTED
            ) {
                assert_eq!(event.topic, expected, "unexpected approval channel");
                return event.payload.clone();
            }
        }
    })
    .await
    .expect("expected desktop approval was never requested")
}

fn setup_file(h: &Harness) {
    fs::create_dir_all(h.root.join("config")).unwrap();
    fs::write(h.root.join(FILE), "original").unwrap();
}

fn clone_id(value: Value) -> String {
    value["clone_id"].as_str().unwrap().to_owned()
}

fn edit(target: Value) -> Value {
    let mut args = target;
    args["rel_path"] = json!(FILE);
    args["old"] = json!("original");
    args["new"] = json!("from clone");
    args
}

fn write_formal() -> Value {
    json!({"command":"workspace.write","params":{"instance_id":INSTANCE,"rel_path":FILE,"text":"unapproved"}})
}

#[tokio::test]
async fn plan_and_repair_gate_direct_and_indirect_writes() {
    let h = Harness::new().await;
    setup_file(&h);
    let s = Server::start().await;
    h.connect(&s).await;
    let formal = json!({"instance_id":INSTANCE});
    let clone = clone_id(
        h.tool(&s, SID, "clone", "instance.clone", formal.clone())
            .await,
    );
    s.push(batch(vec![
        call(0, "preflight", "mc.preflight", formal.clone()),
        call(
            1,
            "status",
            "mod.bisect",
            json!({"action":"status","clone_id":clone}),
        ),
        call(2, "write", "workspace.edit", edit(formal.clone())),
        call(
            3,
            "start",
            "mod.bisect",
            json!({"action":"start","clone_id":clone,"baseline_run_id":"run_fixture"}),
        ),
    ]));
    s.push(done("plan checked"));
    h.send(SID, "check in Plan", "plan", None).await;
    let req = s.last();
    assert_eq!(result(&req, "preflight")["status"], "OK");
    assert_eq!(result(&req, "status")["phase"], "idle");
    for id in ["write", "start"] {
        assert_eq!(result(&req, id)["error"]["code"], "SANDBOX_VIOLATION");
    }
    assert!(!h.clone_root(&clone).join(".dmc/bisect.json").exists());
    s.push(batch(vec![
        call(0, "direct", "workspace.edit", edit(formal)),
        call(1, "wrapped", "launcher.invoke", write_formal()),
        call(
            2,
            "isolated",
            "workspace.edit",
            edit(json!({"clone_id":clone})),
        ),
    ]));
    s.push(done("repair checked"));
    h.send(SID, "/crash", "auto_edit", Some("builtin.crash"))
        .await;
    let req = s.last();
    for id in ["direct", "wrapped"] {
        assert_eq!(result(&req, id)["error"]["code"], "SANDBOX_VIOLATION");
    }
    assert!(result(&req, "isolated").get("error").is_none());
    assert_eq!(
        fs::read(h.clone_root(&clone).join(FILE)).unwrap(),
        b"from clone"
    );
    assert_eq!(fs::read(h.root.join(FILE)).unwrap(), b"original");
}

#[tokio::test]
async fn denied_desktop_l2_and_timed_l3_leave_no_write_or_run() {
    let h = Harness::new().await;
    setup_file(&h);
    crate::repair::install_java(&h).await;
    let mirrors = h.core.mirrors();
    for source in mirrors.active_snapshots() {
        mirrors.set_mirror_enabled(source.mirror.id(), false);
    }
    let s = Server::start().await;
    h.connect(&s).await;
    let rev = h.core.load_instance(INSTANCE).unwrap().mutation_rev;
    let clone = clone_id(
        h.tool(
            &s,
            SID,
            "clone",
            "instance.clone",
            json!({"instance_id":INSTANCE}),
        )
        .await,
    );
    let mut rx = h.core.events().subscribe();
    for (id, cmd, args, topic) in [
        (
            "l2",
            "launcher.invoke",
            write_formal(),
            TOPIC_AI_FEEDBACK_REQUESTED,
        ),
        (
            "l3",
            "mc.launch",
            json!({"clone_id":clone}),
            TOPIC_DESKTOP_L3_APPROVAL_REQUESTED,
        ),
    ] {
        s.push(batch(vec![call(0, id, cmd, args)]));
        let (turn, ()) = tokio::join!(h.send(SID, "try the operation", "default", None), async {
            let p = card(&mut rx, topic).await;
            let req = p["request_id"].as_str().unwrap();
            if id == "l2" {
                assert_eq!(p["session_id"], SID);
                assert_eq!(p["card"]["kind"], "approval");
                assert_eq!(p["card"]["card"]["tool_name"], "workspace.write");
                assert_eq!(p["card"]["card"]["target_summary"], FILE);
                assert!(h
                    .bridge
                    .resolve_ai_feedback(req, FeedbackDecision::Denied, None)
                    .unwrap());
            } else {
                assert_eq!(p["origin_session_id"], SID);
                assert_eq!(p["command"], "mc.launch");
                assert_eq!(p["fixed_timeout_secs"], 60);
                assert!(p["target_summary"].as_str().unwrap().contains("java_path="));
                assert!(h
                    .bridge
                    .resolve_l3_approval(req, L3Decision::Denied)
                    .unwrap());
            }
        });
        assert_eq!(
            turn["status"],
            json!({"kind":"stopped_by_feedback","decision":"denied"})
        );
        let journal =
            fs::read_to_string(h.root.join(".dmc/sessions").join(format!("{SID}.jsonl"))).unwrap();
        let receipts: Vec<Value> = journal
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|v| v["type"] == "tool_result" && v["turn_id"] == turn["turn_id"])
            .collect();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0]["status"], "APPROVAL_DENIED");
        assert_eq!(receipts[0]["synthetic"], true);
    }
    assert_eq!(fs::read(h.root.join(FILE)).unwrap(), b"original");
    assert_eq!(h.core.load_instance(INSTANCE).unwrap().mutation_rev, rev);
    assert!(h
        .core
        .db()
        .unwrap()
        .latest_clone_run_id(&clone)
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn apply_checks_formal_base_then_compares_captured_diff_under_lock() {
    let h = Harness::new().await;
    setup_file(&h);
    let s = Server::start().await;
    h.connect(&s).await;
    let rev = h.core.load_instance(INSTANCE).unwrap().mutation_rev;
    for (id, before) in [("base", true), ("cas", false)] {
        fs::write(h.root.join(FILE), "original").unwrap();
        let clone = clone_id(
            h.tool(
                &s,
                SID,
                &format!("clone_{id}"),
                "instance.clone",
                json!({"instance_id":INSTANCE}),
            )
            .await,
        );
        let local = h.clone_root(&clone).join(FILE);
        h.tool(
            &s,
            SID,
            &format!("edit_{id}"),
            "workspace.edit",
            edit(json!({"clone_id":clone})),
        )
        .await;
        if before {
            fs::write(h.root.join(FILE), "competing edit").unwrap();
        }
        let mut rx = h.core.events().subscribe();
        let (answer, ()) = tokio::join!(
            h.tool(
                &s,
                SID,
                id,
                "instance.apply_clone",
                json!({"clone_id":clone})
            ),
            async {
                let p = card(&mut rx, TOPIC_AI_FEEDBACK_REQUESTED).await;
                assert_eq!(p["card"]["kind"], "clone_diff");
                let diff = &p["card"]["card"];
                assert_eq!(diff["selection"]["selected_paths"], json!([FILE]));
                assert_eq!(
                    diff["report"]["entries"][0]["conflicts_with_formal"],
                    before
                );
                if !before {
                    fs::write(h.root.join(FILE), "competing edit").unwrap();
                }
                assert!(h
                    .bridge
                    .resolve_ai_feedback(
                        p["request_id"].as_str().unwrap(),
                        FeedbackDecision::Approved,
                        None
                    )
                    .unwrap());
            }
        );
        assert_eq!(
            answer["error"]["code"],
            if before {
                "CLONE_BASE_CONFLICT"
            } else {
                "CONFLICT"
            }
        );
        assert_eq!(fs::read(local).unwrap(), b"from clone");
        assert_eq!(fs::read(h.root.join(FILE)).unwrap(), b"competing edit");
        assert_eq!(h.core.load_instance(INSTANCE).unwrap().mutation_rev, rev);
    }
}
