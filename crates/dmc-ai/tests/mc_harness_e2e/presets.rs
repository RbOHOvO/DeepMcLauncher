//! Verify desktop preset admission, turn-local activation, planning and immutable replay.

use std::fs;

use dmc_core::ErrorCode;
use serde_json::{json, Value};

use crate::{
    fixture::{scope, Harness, API_KEY, INSTANCE},
    sse::{batch, call, done, layer1, result, Server},
};

const CUSTOM: &str = "user.render-debug";
const ORIGINAL: &str = "Compare the attached renderer capture against the last clean run.";
const UPDATED: &str = "Collect fresh renderer measurements for the next diagnosis.";
const SID: &str = "preset-history";
const IMAGE: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+c3S8AAAAASUVORK5CYII=";
const V2_LAYER1: &str = "7693595459ad75fcfb9acfd348df94a8533703d3d605fe44de3e377bc5d99340";

fn custom(cmd: &str, template: &str, revision: u64) -> Value {
    json!({"expected_revision":revision,
        "preset":{"id":CUSTOM,"cmd":cmd,"name":"Renderer debug","system_template":template}})
}

#[tokio::test]
async fn registry_rejects_collision_secret_and_wrong_scope_offline() {
    let h = Harness::new().await;
    let initial = h.invoke("ai.presets_list", json!({})).await;
    h.core.redactor().register("fixture", API_KEY);
    let bad = [
        (custom("crash", ORIGINAL, 0), ErrorCode::Conflict),
        (custom("render-debug", API_KEY, 0), ErrorCode::InvalidParams),
    ];
    for (params, expected) in bad {
        let err = h.try_invoke("ai.presets_upsert", params).await.unwrap_err();
        assert_eq!(err.code, expected);
    }
    let err = h
        .try_invoke(
            "ai.send_message",
            json!({
                "scope":{"kind":"global"}, "session_id":"global-preset", "text":"/crash",
                "preset_id":"builtin.crash"
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    assert_eq!(h.invoke("ai.presets_list", json!({})).await, initial);
}

#[tokio::test]
async fn slash_presets_freeze_each_activation_and_plan_blocks_writes() {
    let h = Harness::new().await;
    let server = Server::start().await;
    h.connect(&server).await;
    let registry = h
        .invoke("ai.presets_upsert", custom("render-debug", ORIGINAL, 0))
        .await;
    assert_eq!(registry, h.invoke("ai.presets_list", json!({})).await);
    let path = h.core.paths().unwrap().app_dir.join("presets.toml");
    assert!(fs::read_to_string(path).unwrap().contains(ORIGINAL));

    for cmd in ["crash", "bisect", "perf", "render-debug", "pack", "migrate"] {
        let preset = registry["presets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["cmd"] == cmd)
            .unwrap();
        let id = preset["id"].as_str().unwrap();
        let template = preset["system_template"].as_str().unwrap();
        let plan = matches!(cmd, "pack" | "migrate");
        let bare = format!("/{cmd}");
        let sid = if cmd == "render-debug" { SID } else { cmd };

        // Isolate each activation. A previous /crash gate must not explain a /pack refusal.
        if plan {
            server.push(batch(vec![call(
                0,
                "plan-edit",
                "workspace.edit",
                json!({
                    "instance_id":INSTANCE, "rel_path":"config/settings.toml", "old":"0","new":"9"
                }),
            )]));
        }
        server.push(done("Workflow complete."));
        let turn = if cmd == "render-debug" {
            h.invoke("ai.send_message",json!({
                "scope":scope(),"session_id":sid,"text":bare,"mode":"auto_edit","preset_id":id,
                "images":[{"mime_type":"image/png","file_name":"renderer.png","data_base64":IMAGE}]
            })).await
        } else {
            h.send(sid, &bare, "auto_edit", Some(id)).await
        };
        assert_eq!(turn["status"]["kind"], "completed", "{turn}");
        let request = server.last();
        let messages = request["messages"].as_array().unwrap();
        let containing: Vec<_> = messages
            .iter()
            .filter(|m| m["content"].to_string().contains(template))
            .collect();
        assert_eq!(containing.len(), 1, "preset {cmd}");
        let user = containing[0];
        assert_eq!(user["role"], "user");
        let text = if cmd == "render-debug" {
            let parts = user["content"].as_array().unwrap();
            assert_eq!(
                parts[1]["image_url"]["url"],
                format!("data:image/png;base64,{IMAGE}")
            );
            parts[0]["text"].as_str().unwrap()
        } else {
            user["content"].as_str().unwrap()
        };
        assert_eq!(text.matches(template).count(), 1);
        assert!(text.contains(&format!(
            "请执行「{}」工作流。",
            preset["name"].as_str().unwrap()
        )));

        let opened = h
            .invoke("ai.session_open", json!({"scope":scope(),"session_id":sid}))
            .await;
        let events = opened["events"].as_array().unwrap();
        let at = events
            .iter()
            .position(|e| e["type"] == "turn_preset_applied")
            .unwrap();
        let activation = &events[at];
        let input = &events[at + 1];
        assert_eq!(activation["id"], id);
        assert_eq!(activation["template_revision"], preset["template_revision"]);
        assert_eq!(activation["instruction"], template);
        assert_eq!(input["type"], "user_input");
        assert_eq!(input["turn_id"], turn["turn_id"]);
        assert_eq!(input["turn_id"], activation["turn_id"]);
        assert_eq!(input["mode"], if plan { "plan" } else { "auto_edit" });
        if plan {
            assert_eq!(
                result(&request, "plan-edit")["error"]["code"],
                "SANDBOX_VIOLATION"
            );
            assert_eq!(
                fs::read_to_string(h.root.join("config/settings.toml")).unwrap(),
                "value = 0"
            );
            assert_eq!(h.core.load_instance(INSTANCE).unwrap().mutation_rev, 0);
        }
    }

    let updated = h
        .invoke("ai.presets_upsert", custom("render-debug", UPDATED, 1))
        .await;
    assert_eq!(updated["revision"], 2);
    let h = h.reopen();
    assert_eq!(h.invoke("ai.presets_list", json!({})).await, updated);
    server.push(done("History replayed."));
    h.send(SID, "Recall the previous workflow.", "default", None)
        .await;
    let messages = server.last()["messages"].to_string();
    assert_eq!(messages.matches(ORIGINAL).count(), 1);
    assert!(!messages.contains(UPDATED));
    server.push(done("Updated workflow activated."));
    h.send(SID, "", "default", Some(CUSTOM)).await;
    let messages = server.last()["messages"].to_string();
    assert_eq!(messages.matches(ORIGINAL).count(), 1);
    assert_eq!(messages.matches(UPDATED).count(), 1);
    for bytes in server.raw() {
        assert_eq!(layer1(&bytes), V2_LAYER1);
    }
}
