//! Bisect nine real Fabric mods through the AI tools while retaining their nested alias provider.

use crate::fixture::{jar, stored_zip, Harness, INSTANCE};
use crate::repair::{install_java, launch, put, with_card};
use crate::sse::Server;
use dmc_core::content::inspector::{InspectionAnomaly, ProviderProof, RequiredProviderGraph};
use dmc_core::{mc::SharedPool, LaunchRequest, LoaderKind};
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs, path::Path, time::Duration};
use tokio_util::sync::CancellationToken;

const SID: &str = "bisect";
const CULPRIT: &str = "mods/culprit.jar";
const LIBRARY: &str = "mods/library.jar";

pub async fn seed_pack(h: &Harness) {
    install_java(h).await;
    let inner = stored_zip(&[(
        "fabric.mod.json",
        br#"{"schemaVersion":1,"id":"inner","version":"2.1.0","provides":["fixture_shared"]}"#,
    )]);
    let outer = stored_zip(&[
        ("fabric.mod.json",br#"{"schemaVersion":1,"id":"library","version":"1.0.0","jars":[{"file":"META-INF/jars/inner.jar"}]}"#),
        ("META-INF/jars/inner.jar",&inner),
    ]);
    put(&h.root.join(LIBRARY), &outer);
    put(
        &h.root.join("config/bisect.txt"),
        b"require library in every process",
    );
    for name in [
        "alpha", "culprit", "normal0", "normal1", "normal2", "normal3", "normal4", "normal5",
        "normal6",
    ] {
        jar(
            &h.root.join(format!("mods/{name}.jar")),
            json!({
                "schemaVersion":1,"id":name,"version":"1.0.0","depends":{"fixture_shared":">=2"}
            }),
        );
    }
}

fn enabled(root: &Path) -> BTreeSet<String> {
    fs::read_dir(root.join("mods"))
        .unwrap()
        .map(|r| r.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".jar"))
        .map(|name| format!("mods/{name}"))
        .collect()
}

async fn assert_dependencies(h: &Harness, clone: &str) {
    let report = h
        .core
        .inspect_target_mods(INSTANCE, Some(clone))
        .await
        .unwrap();
    assert!(
        report
            .anomalies
            .iter()
            .all(|issue| !matches!(issue, InspectionAnomaly::MissingDependency { .. })),
        "{:?}",
        report.anomalies
    );
    let graph = RequiredProviderGraph::new(LoaderKind::Fabric, &report);
    for name in enabled(&h.clone_root(clone))
        .iter()
        .filter(|name| *name != LIBRARY)
    {
        let edge = &graph.requirements()[name][0];
        assert_eq!(edge.capability, "fixture_shared");
        assert_eq!(edge.providers.len(), 1);
        assert_eq!(edge.providers[0].proof, ProviderProof::Alias);
        let source = edge.providers[0].location.source.as_ref().unwrap();
        assert_eq!(source.file_name, "library.jar");
        assert_eq!(source.nested_entries, ["META-INF/jars/inner.jar"]);
    }
}

async fn action(h: &Harness, server: &Server, id: &str, params: Value) -> Value {
    h.tool(server, SID, id, "mod.bisect", params).await
}

#[tokio::test]
async fn bisection_reopens_records_idempotently_and_restores_mask() {
    let mut h = Harness::new().await;
    let server = Server::start().await;
    h.connect(&server).await;
    seed_pack(&h).await;
    let create = |id| json!({"instance_id":id});
    let meta = h
        .tool(&server, SID, "clone", "instance.clone", create(INSTANCE))
        .await;
    let clone = meta["clone_id"].as_str().unwrap();
    let path = h.clone_root(clone);
    let original = enabled(&path);
    assert_eq!(original.len(), 10);
    assert_dependencies(&h, clone).await;
    let other = h
        .tool(&server, SID, "other", "instance.clone", create(INSTANCE))
        .await;
    let other_run = launch(
        &h,
        &server,
        SID,
        "other_run",
        other["clone_id"].as_str().unwrap(),
    )
    .await;
    let baseline = launch(&h, &server, SID, "baseline", clone).await;
    assert_eq!(
        h.core
            .db()
            .unwrap()
            .get_run(&baseline)
            .unwrap()
            .unwrap()
            .exit_code,
        Some(7)
    );
    let mut view = action(
        &h,
        &server,
        "start",
        json!({"action":"start","clone_id":clone,"baseline_run_id":baseline}),
    )
    .await;
    assert_eq!(view["pinned_dependencies"], json!([LIBRARY]), "{view}");
    assert_eq!(view["remaining_suspects"].as_array().unwrap().len(), 9);
    let campaign = view["campaign_id"].clone();
    let denied = with_card(
        &h,
        SID,
        "clone_diff",
        h.tool(
            &server,
            SID,
            "apply_busy",
            "instance.apply_clone",
            json!({"clone_id":clone}),
        ),
        |_| None,
    )
    .await;
    assert_eq!(denied["error"]["code"], "BISECT_ACTIVE");
    let mut trials = 0;
    let mut player_cards = 0;
    while !view["current_trial"].is_null() {
        trials += 1;
        assert!(
            trials <= 4,
            "nine suspects, control differs only in culprit: {view}"
        );
        let trial = view["current_trial"].clone();
        let expected: BTreeSet<String> =
            serde_json::from_value(trial["enabled_paths"].clone()).unwrap();
        assert_eq!(enabled(&path), expected);
        assert!(expected.contains(LIBRARY));
        assert_dependencies(&h, clone).await;

        if trials == 2 {
            h = h.reopen();
            let resumed = action(
                &h,
                &server,
                "status",
                json!({"action":"status","clone_id":clone}),
            )
            .await;
            assert_eq!(resumed["current_trial"], trial);
            assert_eq!(resumed["campaign_id"], campaign);
            assert_eq!(resumed["revision"], view["revision"]);
            assert_eq!(enabled(&path), expected);
        }
        let run = launch(&h, &server, SID, &format!("launch_{trials}"), clone).await;
        let failed = expected.contains(CULPRIT);
        assert_eq!(
            h.core
                .db()
                .unwrap()
                .get_run(&run)
                .unwrap()
                .unwrap()
                .exit_code,
            Some(if failed { 7 } else { 0 })
        );
        let record = json!({
            "action":"record","clone_id":clone,"campaign_id":campaign,"expected_revision":view["revision"],
            "trial_id":trial["trial_id"],"trial_run_id":run
        });
        if trials == 1 {
            for (id, wrong_run, code) in [
                ("other_clone", &other_run, "INVALID_PARAMS"),
                ("stale", &baseline, "CONFLICT"),
            ] {
                let mut invalid = record.clone();
                invalid["trial_run_id"] = json!(wrong_run);
                let refused = action(&h, &server, id, invalid).await;
                assert_eq!(refused["error"]["code"], code, "{refused}");
                assert_eq!(enabled(&path), expected);
            }
        }
        let id = format!("record_{trials}");
        let submit = action(&h, &server, &id, record.clone());
        view = if failed {
            submit.await
        } else {
            player_cards += 1;
            with_card(&h, SID, "trial_observation", submit, |card| {
                for field in [
                    "clone_id",
                    "campaign_id",
                    "expected_revision",
                    "trial_id",
                    "trial_run_id",
                ] {
                    assert_eq!(card[field], record[field], "{field}");
                }
                assert_eq!(
                    card["choices"],
                    json!(["reproduced", "not_reproduced", "inconclusive"])
                );
                Some(vec!["not_reproduced".into()])
            })
            .await
        };
        let receipt = &view["receipt"];
        assert_eq!(receipt["observation"]["fingerprints_unchanged"], true);
        assert_eq!(
            receipt["outcome"],
            if failed {
                "reproduced"
            } else {
                "not_reproduced"
            }
        );
        assert_eq!(
            receipt["source"],
            if failed { "run_log" } else { "verified_player" }
        );
        let after = enabled(&path);
        let retry = action(&h, &server, &format!("repeat_{trials}"), record).await;
        assert_eq!(retry["receipt"], *receipt);
        assert_eq!(retry["revision"], view["revision"]);
        assert_eq!(retry["current_trial"], view["current_trial"]);
        assert_eq!(retry["changed"], false);
        assert_eq!(enabled(&path), after);
    }
    assert!(player_cards > 0);
    assert_eq!(view["verdict"], "confirmed");
    assert_eq!(view["remaining_suspects"], json!([CULPRIT]));
    let reset = action(&h,&server,"reset",json!({"action":"reset","clone_id":clone,"campaign_id":campaign,"expected_revision":view["revision"]})).await;
    assert_eq!(reset["phase"], "idle");
    assert!(!path.join(".dmc/bisect.json").exists());
    assert_eq!(enabled(&path), original);
    for name in &original {
        assert_eq!(
            fs::read(path.join(name)).unwrap(),
            fs::read(h.root.join(name)).unwrap()
        );
        assert!(!path.join(format!("{name}.disabled")).exists());
    }
    assert!(
        !h.core
            .diff_instance_clone(clone)
            .await
            .unwrap()
            .trial_verified
    );
}

/// Separately exercise the native child, exit settlement and parsed fixture graph on hosts without loopback.
#[tokio::test]
async fn offline_native_fixture_reproduces_baseline_and_pins_alias() {
    let h = Harness::new().await;
    seed_pack(&h).await;
    let id = h
        .core
        .create_instance_clone(INSTANCE)
        .await
        .unwrap()
        .clone_id;
    assert_dependencies(&h, &id).await;
    let run = core_trial(&h, &id, 7).await;
    let start = serde_json::from_value(json!({"clone_id":id,"baseline_run_id":run})).unwrap();
    let mut view = h.core.bisect_start(start).await.unwrap();
    assert_eq!(view.pinned_dependencies, [LIBRARY]);
    assert_eq!(view.remaining_suspects.len(), 9);
    // Calibrate the child output against real classifications, including an ambiguous clean control.
    use dmc_core::mc::clones::bisect::{
        BisectRecordRequest, TrialOutcome, VerifiedPlayerObservation,
    };
    let mut valid = 0;
    let mut player_choices = 0;
    while let Some(trial) = view.current_trial {
        valid += 1;
        assert!(valid <= 4);
        let reproduced = trial.enabled_paths.iter().any(|p| p == CULPRIT);
        let trial_run_id = core_trial(&h, &id, if reproduced { 7 } else { 0 }).await;
        let request = BisectRecordRequest {
            clone_id: id.clone(),
            campaign_id: view.campaign_id.clone().unwrap(),
            expected_revision: view.revision,
            trial_id: trial.trial_id,
            trial_run_id,
        };
        let observed = h
            .core
            .bisect_status(&id)
            .await
            .unwrap()
            .current_trial
            .unwrap();
        let player = if reproduced {
            assert_eq!(observed.observed_outcome, Some(TrialOutcome::Reproduced));
            None
        } else {
            player_choices += 1;
            assert_eq!(observed.observed_outcome, Some(TrialOutcome::Inconclusive));
            Some(VerifiedPlayerObservation::from_verified_selection(
                request.clone(),
                TrialOutcome::NotReproduced,
            ))
        };
        view = h.core.bisect_record(request, player).await.unwrap();
    }
    assert!(player_choices > 0);
    assert_eq!(view.remaining_suspects, [CULPRIT]);
    assert_eq!(
        view.verdict,
        Some(dmc_core::content::bisect::BisectVerdict::Confirmed)
    );
}

async fn core_trial(h: &Harness, id: &str, expected_exit: i32) -> String {
    let pool = SharedPool::from_data_root(&h.core.paths().unwrap().data_root);
    let version =
        serde_json::from_slice(&fs::read(pool.version_json_path("1.21.1").unwrap()).unwrap())
            .unwrap();
    let req: LaunchRequest = serde_json::from_value(json!({
        "instance_id":INSTANCE,"clone_id":id,"force_multi_launch":false
    }))
    .unwrap();
    let mut events = h.core.events().subscribe();
    let run = h
        .core
        .launch_instance(&req, &version, None, CancellationToken::new())
        .await
        .unwrap()
        .run_id;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let e = events.recv().await.unwrap();
            if e.topic == "mc.process_state"
                && e.payload["run_id"] == run
                && e.payload["state"] == "EXITED"
            {
                assert_eq!(e.payload["exit_code"], expected_exit);
                break;
            }
        }
    })
    .await
    .unwrap();
    run
}
