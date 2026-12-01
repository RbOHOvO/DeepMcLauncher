//! Run a real clone repair, approve a subset of its diff and undo the committed revision.

use crate::fixture::{jar, scope, stored_zip, Harness, INSTANCE};
use crate::sse::{batch, call, done, result, Server};
use dmc_ai::{FeedbackDecision, TOPIC_AI_FEEDBACK_REQUESTED, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED};
use dmc_core::events::{TOPIC_MC_LOG_BATCH, TOPIC_MC_PROCESS_STATE};
use dmc_core::mc::SharedPool;
use dmc_core::net::mirrors::BmclapiMirror;
use dmc_core::{DmcEventEnvelope, JavaMode, L3Decision, LoaderKind, RunState};
use serde_json::{json, Value};
use std::{fs, future::Future, path::Path, process::Command, sync::Arc, time::Duration};
use tokio::sync::broadcast;

const FIXTURE_JAVA: &str = r#"
//! Native child process accepting the real launcher's JVM and game arguments.
use std::{env, path::Path};
fn main() {
    assert!(env::args_os().any(|arg| arg == "fixture.Main"), "unexpected launch arguments");
    assert!(!Path::new("saves").exists(), "launched outside isolated clone");
    if Path::new("config/bisect.txt").exists() {
        assert!(Path::new("mods/library.jar").is_file(), "required provider disabled");
        assert!(!Path::new("mods/library.jar.disabled").exists());
    }
    if Path::new("mods/culprit.jar").exists() {
        eprintln!("[main/ERROR] fixture.BrokenException: failed to initialize");
        std::process::exit(7);
    }
    if Path::new("config/hold.txt").exists() {
        println!("[main/INFO]: Main menu ready");
        // mc.stop terminates this child. The timeout bounds its lifetime if the parent fails.
        std::thread::park_timeout(std::time::Duration::from_secs(60));
    } else {
        println!("[main/INFO]: fixture closed");
    }
}
"#;

pub fn put(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

/// libtest rejects ordinary JVM flags. Build a small native child with the host Rust toolchain.
pub async fn install_java(h: &Harness) {
    let paths = h.core.paths().unwrap();
    let bin = paths
        .app_dir
        .join(format!("fixture-java{}", std::env::consts::EXE_SUFFIX));
    let source = paths.app_dir.join("fixture_java.rs");
    put(&source, FIXTURE_JAVA.as_bytes());
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = Command::new(rustc)
        .arg(&source)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut config = h.core.load_instance(INSTANCE).unwrap();
    config.runtime.java_mode = JavaMode::Custom;
    config.runtime.java_path = bin.to_str().unwrap().to_owned();
    config.game.loader = LoaderKind::Fabric;
    config.game.loader_version = "0.16.0".into();
    h.core.save_instance(&mut config).await.unwrap();
    h.core
        .add_offline_account("FixturePlayer", None, true)
        .await
        .unwrap();
    let pool = SharedPool::from_data_root(&paths.data_root);
    let version = config.game.mc_version;
    put(
        &pool.version_json_path(&version).unwrap(),
        json!({
            "id":version, "mainClass":"fixture.Main", "libraries":[],
            "javaVersion":{"majorVersion":21,"component":"java-runtime-delta"}
        })
        .to_string()
        .as_bytes(),
    );
    put(
        &pool.client_jar_path(&version).unwrap(),
        &stored_zip(&[("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n")]),
    );
}

fn local_loader(h: &Harness, server: &Server) {
    let mirrors = h.core.mirrors();
    for source in mirrors.active_snapshots() {
        mirrors.set_mirror_enabled(source.mirror.id(), false);
    }
    let mirror = BmclapiMirror::new(100, 1).with_base_url(server.base.trim_end_matches("/v1"));
    mirrors.register(Arc::new(mirror), true);
}

type Events = broadcast::Receiver<Arc<DmcEventEnvelope>>;

async fn event(rx: &mut Events, topic: &str, matches: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let evt = rx.recv().await.unwrap();
            if evt.topic == topic && matches(&evt.payload) {
                return evt.payload.clone();
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("did not receive {topic}"))
}

/// Check the desktop's L3 binding before unblocking exactly this launch.
async fn approve_java(h: &Harness, rx: &mut Events, sid: &str) {
    let approval = event(rx, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED, |_| true).await;
    assert_eq!(approval["origin_session_id"], sid);
    assert_eq!(approval["command"], "mc.launch");
    assert_eq!(approval["fixed_timeout_secs"], 60);
    assert!(approval["target_summary"]
        .as_str()
        .unwrap()
        .contains("fixture-java"));
    assert!(h
        .bridge
        .resolve_l3_approval(
            approval["request_id"].as_str().unwrap(),
            L3Decision::Approved
        )
        .unwrap());
}

pub async fn launch(h: &Harness, server: &Server, sid: &str, id: &str, clone: &str) -> String {
    local_loader(h, server);
    let mut approvals = h.core.events().subscribe();
    let mut exits = h.core.events().subscribe();
    let (handle, ()) = tokio::join!(
        h.tool(server, sid, id, "mc.launch", json!({"clone_id":clone})),
        approve_java(h, &mut approvals, sid)
    );
    let run = handle["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("failed to launch: {handle}"));
    event(&mut exits, TOPIC_MC_PROCESS_STATE, |e| {
        e["run_id"] == run && e["state"] == "EXITED"
    })
    .await;
    let record = h.core.db().unwrap().get_run(run).unwrap().unwrap();
    assert!(record.is_clone && record.pid.is_some());
    assert_eq!(record.clone_id.as_deref(), Some(clone));
    assert_eq!(record.state, RunState::Exited);
    run.into()
}

pub async fn with_card<T>(
    h: &Harness,
    sid: &str,
    kind: &str,
    work: impl Future<Output = T>,
    select: impl FnOnce(&Value) -> Option<Vec<String>>,
) -> T {
    let mut rx = h.core.events().subscribe();
    let (value, ()) = tokio::join!(work, async {
        let feedback = event(&mut rx, TOPIC_AI_FEEDBACK_REQUESTED, |_| true).await;
        assert_eq!(feedback["session_id"], sid);
        assert_eq!(feedback["card"]["kind"], kind);
        let selected = select(&feedback["card"]["card"]);
        assert!(h
            .bridge
            .resolve_ai_feedback(
                feedback["request_id"].as_str().unwrap(),
                FeedbackDecision::Approved,
                selected
            )
            .unwrap());
    });
    value
}

fn one(id: &str, cmd: &str, args: Value) -> Value {
    batch(vec![call(0, id, cmd, args)])
}

#[tokio::test]
async fn crash_repair_apply_selected_files_and_undo() {
    let h = Harness::new().await;
    let server = Server::start().await;
    h.connect(&server).await;
    install_java(&h).await;
    local_loader(&h, &server);
    const SID: &str = "repair";
    const MOD: &str = "mods/culprit.jar";
    const OFF: &str = "mods/culprit.jar.disabled";
    const SAVE: &str = "saves/world/level.dat";
    const SETTINGS: &str = "config/settings.toml";
    let hook = h.core.paths().unwrap().app_dir.join("hook-executed");
    let mut cfg = h.core.load_instance(INSTANCE).unwrap();
    cfg.hooks.pre_launch = format!("echo ran > \"{}\"", hook.display());
    cfg.hooks.post_exit = cfg.hooks.pre_launch.clone();
    h.core.save_instance(&mut cfg).await.unwrap();
    let original_rev = h.core.load_instance(INSTANCE).unwrap().mutation_rev;
    put(&h.root.join(SAVE), b"formal world\0sentinel");
    put(&h.root.join("config/hold.txt"), b"wait for controlled stop");
    put(&h.root.join("crash-reports/crash-2026-01-01-client.txt"), b"---- Minecraft Crash Report ----\norg.spongepowered.asm.mixin.transformer.throwables.MixinTransformerError: culprit.mixins.json\n");
    jar(
        &h.root.join(MOD),
        json!({"schemaVersion":1,"id":"culprit","version":"1.0.0","name":"Culprit"}),
    );
    let original_jar = fs::read(h.root.join(MOD)).unwrap();
    let sha = dmc_core::storage::sha256_file_sync(&h.root.join(MOD)).unwrap();

    server.push(one(
        "crash",
        "crash.analyze",
        json!({"instance_id":INSTANCE}),
    ));
    server.then(|r| {
        assert!(result(r, "crash")
            .to_string()
            .to_lowercase()
            .contains("mixin"));
        one("inspect", "jar.inspect", json!({"instance_id":INSTANCE}))
    });
    server.then(|r| {
        assert!(result(r, "inspect").to_string().contains("culprit"));
        one("clone", "instance.clone", json!({"instance_id":INSTANCE}))
    });
    server.then(|r| {
        let cid = &result(r, "clone")["clone_id"];
        batch(vec![
            call(
                0,
                "edit",
                "workspace.edit",
                json!({"clone_id":cid,"rel_path":SETTINGS,"old":"value = 0","new":"value = 1"}),
            ),
            call(
                1,
                "toggle",
                "mod.toggle",
                json!({"clone_id":cid,"rel_path":MOD,"enabled":false}),
            ),
        ])
    });
    server.then(|r| {
        for id in ["edit", "toggle"] {
            assert!(
                result(r, id).get("error").is_none(),
                "{id}: {}",
                result(r, id)
            );
        }
        one(
            "launch",
            "mc.launch",
            json!({"clone_id":result(r,"clone")["clone_id"]}),
        )
    });
    server.push(done("Trial started."));
    let mut approvals = h.core.events().subscribe();
    let mut logs = h.core.events().subscribe();
    let (turn, ()) = tokio::join!(
        h.send(SID, "Repair the crash", "default", Some("builtin.crash")),
        approve_java(&h, &mut approvals, SID)
    );
    assert_eq!(turn["status"]["kind"], "completed");
    let r = server.last();
    let clone = result(&r, "clone")["clone_id"].as_str().unwrap().to_owned();
    let root = h.clone_root(&clone);
    let run = result(&r, "launch")["run_id"].as_str().unwrap().to_owned();
    event(&mut logs, TOPIC_MC_LOG_BATCH, |e| {
        e["run_id"] == run && e["lines"].to_string().contains("Main menu ready")
    })
    .await;
    assert!(!root.join("saves").exists());
    let clone_cfg = fs::read_to_string(root.join("instance.toml")).unwrap();
    assert!(clone_cfg.contains("pre_launch = \"\"") && clone_cfg.contains("post_exit = \"\""));
    assert!(!hook.exists());
    assert_eq!(fs::read(h.root.join(MOD)).unwrap(), original_jar);

    server.push(one("read", "log.read", json!({"run_id":run})));
    let stopping = run.clone();
    server.then(move |r| {
        assert!(result(r, "read")["lines"]
            .to_string()
            .contains("Main menu ready"));
        one("stop", "mc.stop", json!({"run_id":stopping}))
    });
    let diff = clone.clone();
    let meta_path = root.join("clone_meta.json");
    let before: Value = serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    assert_eq!(before["pending_trial_run_id"], run);
    for file in ["instance.toml", SETTINGS, OFF] {
        assert_eq!(
            before["launch_fingerprints"][file],
            dmc_core::storage::sha256_file_sync(&root.join(file)).unwrap()
        );
    }
    let expected_run = run.clone();
    server.then(move |r| {
        assert_eq!(result(r, "stop"), Value::Null);
        let after: Value = serde_json::from_slice(&fs::read(meta_path).unwrap()).unwrap();
        assert_eq!(after["last_observation"]["run_id"], expected_run);
        assert_eq!(after["last_observation"]["exit_kind"], "controlled_stop");
        assert_eq!(after["last_observation"]["fingerprints_unchanged"], true);
        assert_eq!(
            after["verified_fingerprints"],
            before["launch_fingerprints"]
        );
        one("diff", "instance.diff_clone", json!({"clone_id":diff}))
    });
    server.then(|r| {
        let diff = result(r, "diff");
        assert_eq!(diff["verification_status"], "verified_full", "{diff}");
        assert_eq!(diff["entries"].as_array().unwrap().len(), 3);
        one(
            "apply",
            "instance.apply_clone",
            json!({"clone_id":diff["clone_id"],"selected_items":[MOD,OFF]}),
        )
    });
    server.push(done("Approved mod repair applied."));
    let applied = with_card(
        &h,
        SID,
        "clone_diff",
        h.send(SID, "Apply the mod repair", "default", None),
        |card| {
            assert_eq!(card["report"]["trial_verified"], true);
            assert_eq!(
                card["selection"]["verification_status"],
                "unverified_partial_selection"
            );
            assert_eq!(card["selection"]["selected_paths"], json!([MOD, OFF]));
            Some(vec![MOD.into(), OFF.into()])
        },
    )
    .await;
    let record = h.core.db().unwrap().get_run(&run).unwrap().unwrap();
    assert_eq!(record.state, RunState::Exited);
    assert!(record.pid.is_some() && record.stopped_by_user);
    let change = result(&server.last(), "apply");
    assert_eq!(change["applied_paths"], json!([MOD, OFF]));
    assert_eq!(change["before_rev"], original_rev);
    assert_eq!(change["after_rev"], original_rev + 1);
    assert_eq!(
        change["verification_status"],
        "unverified_partial_selection"
    );
    assert_eq!(
        h.core.load_instance(INSTANCE).unwrap().mutation_rev,
        original_rev + 1
    );
    assert!(h.core.trash_store().unwrap().has_valid_blob(&sha).unwrap());
    assert!(h
        .core
        .list_instance_snapshots(INSTANCE)
        .await
        .unwrap()
        .iter()
        .any(|s| change["snapshot_id"] == s.snapshot_id));
    assert!(!root.exists() && !h.root.join(".dmc/pending_op.json").exists());
    assert_eq!(fs::read(h.root.join(OFF)).unwrap(), original_jar);
    assert!(!h.root.join(MOD).exists());
    assert_eq!(fs::read(h.root.join(SETTINGS)).unwrap(), b"value = 0");

    let undo = h.invoke("ai.undo_turn",json!({"scope":scope(),"session_id":SID,"turn_id":applied["turn_id"],"instance_id":INSTANCE})).await;
    assert_eq!(undo["outcome"]["status"], "rolled_back");
    assert_eq!(
        h.core.load_instance(INSTANCE).unwrap().mutation_rev,
        original_rev + 2
    );
    assert_eq!(fs::read(h.root.join(MOD)).unwrap(), original_jar);
    assert!(!h.root.join(OFF).exists());
    assert_eq!(
        fs::read(h.root.join(SAVE)).unwrap(),
        b"formal world\0sentinel"
    );
    assert!(!hook.exists());
}
