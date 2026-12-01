//! Exercise clone trials and offline command dispatch through their public entry points.

use std::{fs, io::Write, path::Path, time::Duration};

use dmc_core::{
    commands::{CommandDispatcher, DispatchChannel},
    content::bisect::BisectVerdict,
    events::{McProcessStateEvent, TOPIC_MC_PROCESS_STATE},
    mc::{
        clones::{bisect::*, CloneApplyRequest},
        LaunchCommandSpec,
    },
    storage::FsPaths,
    AppCore, CallRequest, ErrorCode, GameSpec, InstanceConfig, LoaderKind, RunState,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[test]
fn fixture_game() {
    if std::env::var_os("DMC_HARNESS_FIXTURE").is_none() {
        return;
    }
    assert!(Path::new("mods/library.jar").is_file());
    if Path::new("mods/broken.jar").exists() {
        eprintln!("\n[main/ERROR] fixture.BrokenException: failed to initialize");
        std::process::exit(7);
    }
    println!("\n[main/INFO]: Main menu ready");
}

fn jar(mods: &Path, name: &str) {
    let mut zip = zip::ZipWriter::new(fs::File::create(mods.join(format!("{name}.jar"))).unwrap());
    zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())
        .unwrap();
    let deps = if name == "library" {
        json!({})
    } else {
        json!({"library":"*"})
    };
    write!(
        zip,
        "{}",
        json!({"schemaVersion":1, "id":name, "version":"1.0.0", "name":name, "depends":deps})
    )
    .unwrap();
    zip.finish().unwrap();
}

async fn launch(core: &AppCore, clone: &str) -> String {
    let mut events = core.events().subscribe();
    let spec = LaunchCommandSpec {
        program: std::env::current_exe().unwrap(),
        args: vec![
            "--exact".into(),
            "fixture_game".into(),
            "--nocapture".into(),
        ],
        working_dir: Default::default(),
        env: [("DMC_HARNESS_FIXTURE".into(), "1".into())].into(),
    };
    let handle = core
        .launch_custom_command_for_instance("pack", Some(clone), &spec, vec![], false)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.topic == TOPIC_MC_PROCESS_STATE {
                let state: McProcessStateEvent =
                    serde_json::from_value(event.payload.clone()).unwrap();
                if state.run_id == handle.run_id && state.state == RunState::Exited {
                    break;
                }
            }
        }
    })
    .await
    .expect("tracked fixture process did not settle");
    handle.run_id
}

#[tokio::test]
async fn tracked_crash_to_confirmed_mod_and_restored_clone() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let core = AppCore::open(FsPaths::from_roots(temp.path().join("app"), &data)).unwrap();
    let cfg = InstanceConfig::new(
        "pack",
        "Pack",
        "2025-01-01T00:00:00Z",
        GameSpec {
            mc_version: "1.21.1".into(),
            loader: LoaderKind::Fabric,
            loader_version: "0.16.0".into(),
        },
    );
    core.create_instance(&cfg).await.unwrap();
    let formal = core.instance_dir("pack").unwrap();
    let mods = formal.join("mods");
    fs::create_dir_all(&mods).unwrap();
    for name in ["alpha", "broken", "good", "library"] {
        jar(&mods, name);
    }
    let clone = core.create_instance_clone("pack").await.unwrap().clone_id;
    let baseline = launch(&core, &clone).await;
    let dispatcher = CommandDispatcher::new(core.clone(), DispatchChannel::OfflineCli);
    let request = |params| CallRequest {
        command: "mc.preflight".into(),
        params,
        confirm_token: None,
    };
    let report = dispatcher
        .dispatch(
            request(json!({"clone_id":clone, "run_id":baseline})),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["target"]["instance_id"], "pack");
    assert_eq!(report["log_groups"][0]["kind"], "exception");
    assert!(dispatcher
        .dispatch(
            request(json!({"instance_id":"pack","run_id":baseline})),
            CancellationToken::new()
        )
        .await
        .is_err());
    let start: BisectStartRequest =
        serde_json::from_value(json!({"clone_id":clone,"baseline_run_id":baseline})).unwrap();
    let mut view = core.bisect_start(start).await.unwrap();
    let campaign = view.campaign_id.clone().unwrap();
    let apply: CloneApplyRequest = serde_json::from_value(json!({"clone_id":clone})).unwrap();
    assert_eq!(
        core.apply_instance_clone(apply).await.unwrap_err().code,
        ErrorCode::BisectActive
    );
    assert_eq!(
        core.toggle_clone_mod("pack", &clone, "library.jar", false)
            .await
            .unwrap_err()
            .code,
        ErrorCode::BisectActive
    );
    assert_eq!(
        core.workspace_edit_clone("pack", &clone, "config/a.toml", "a", "b")
            .await
            .unwrap_err()
            .code,
        ErrorCode::BisectActive
    );
    let mut trials = 0;
    while let Some(trial) = view.current_trial {
        trials += 1;
        assert!(trials <= 4);
        assert!(trial.enabled_paths.iter().any(|s| s == "mods/library.jar"));
        let req = BisectRecordRequest {
            clone_id: clone.clone(),
            campaign_id: campaign.clone(),
            expected_revision: view.revision,
            trial_id: trial.trial_id,
            trial_run_id: launch(&core, &clone).await,
        };
        view = core.bisect_record(req.clone(), None).await.unwrap();
        assert_ne!(
            view.receipt.as_ref().unwrap().outcome,
            TrialOutcome::Inconclusive
        );
        let replay = core.bisect_record(req, None).await.unwrap();
        assert!(!replay.changed);
        assert_eq!(replay.revision, view.revision);
    }
    assert_eq!(view.verdict, Some(BisectVerdict::Confirmed));
    assert_eq!(view.remaining_suspects, ["mods/broken.jar"]);
    let reset = core
        .bisect_reset(BisectResetRequest {
            clone_id: clone.clone(),
            campaign_id: campaign,
            expected_revision: view.revision,
        })
        .await
        .unwrap();
    assert_eq!(reset.phase, BisectPhase::Idle);
    assert!(
        !core
            .diff_instance_clone(&clone)
            .await
            .unwrap()
            .trial_verified
    );
    let root = data.join("clones").join(&clone);
    assert!(!root.join(".dmc/bisect.json").exists());
    assert!(!formal.join(".dmc/bisect.json").exists());
    for name in ["alpha", "broken", "good", "library"] {
        let rel = format!("mods/{name}.jar");
        assert_eq!(
            fs::read(formal.join(&rel)).unwrap(),
            fs::read(root.join(rel)).unwrap()
        );
    }
}
