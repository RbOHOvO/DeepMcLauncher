//! Exercise real clone fingerprints, tracked exit settlement, idempotence and interrupted recovery.

use super::*;
use crate::mc::clones::{self, CloneApplyRequest};
use crate::{storage::FsPaths, AppCore, GameSpec, LoaderKind};
use std::{fs, io::Write, path::PathBuf};
use tempfile::TempDir;

struct Fixture {
    temp: TempDir,
    data: PathBuf,
    clone_id: String,
    root: PathBuf,
    core: AppCore,
}

const CRASH: &str = "[Render thread/ERROR] java.lang.IllegalStateException: example failure\n\tat example.Render.draw(Render.java:12)\n";

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let core = AppCore::open(FsPaths::from_roots(temp.path().join("app"), &data)).unwrap();
        let config = InstanceConfig::new(
            "pack",
            "Pack",
            "2026-01-01",
            GameSpec {
                mc_version: "1.20.1".into(),
                loader: LoaderKind::Fabric,
                loader_version: "0.16.0".into(),
            },
        );
        core.create_instance(&config).await.unwrap();
        let mods = data.join("instances/pack/mods");
        fs::create_dir_all(&mods).unwrap();
        for name in ["alpha", "beta", "gamma", "delta", "library"] {
            let mut jar =
                zip::ZipWriter::new(fs::File::create(mods.join(format!("{name}.jar"))).unwrap());
            jar.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())
                .unwrap();
            let mut descriptor = serde_json::json!({"schemaVersion":1,"id":name,"version":"1.0.0"});
            if name != "library" {
                descriptor["depends"] = serde_json::json!({"library":"*"});
            }
            jar.write_all(descriptor.to_string().as_bytes()).unwrap();
            jar.finish().unwrap();
        }
        fs::write(mods.join("off.jar.disabled"), b"disabled").unwrap();
        let clone = core.create_instance_clone("pack").await.unwrap();
        let root = data.join("clones").join(&clone.clone_id);
        Self {
            temp,
            data,
            root,
            clone_id: clone.clone_id,
            core,
        }
    }

    async fn run(&self, run: &str, text: &str, code: i32) {
        let files = copy::fingerprints(&self.root, true).unwrap();
        clones::record_pending_trial(&self.data, "pack", &self.clone_id, run, files).unwrap();
        let db = self.core.db().unwrap();
        db.insert_run_starting(run, "pack", Some(&self.clone_id))
            .unwrap();
        db.record_run_starting_pid(run, 4242).unwrap();
        let dir = self.root.join(".dmc/game_logs");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{run}.log")), text).unwrap();
        db.mark_run_exited_with_outcome(run, Some(code), false)
            .unwrap();
        clones::trial::settle_trial(&self.data, &self.clone_id, run, db, Default::default())
            .await
            .unwrap();
    }

    fn request(&self) -> BisectStartRequest {
        BisectStartRequest {
            clone_id: self.clone_id.clone(),
            baseline_run_id: "baseline".into(),
            owner: None,
            suspect_paths: vec![],
            pin_paths: vec![],
        }
    }

    async fn start(&self) -> BisectView {
        self.run("baseline", CRASH, 1).await;
        self.core.bisect_start(self.request()).await.unwrap()
    }
}

fn record_req(view: &BisectView, run: &str) -> BisectRecordRequest {
    BisectRecordRequest {
        clone_id: view.clone_id.clone(),
        campaign_id: view.campaign_id.clone().unwrap(),
        expected_revision: view.revision,
        trial_id: view.current_trial.as_ref().unwrap().trial_id.clone(),
        trial_run_id: run.into(),
    }
}

fn reset_req(view: &BisectView) -> BisectResetRequest {
    BisectResetRequest {
        clone_id: view.clone_id.clone(),
        campaign_id: view.campaign_id.clone().unwrap(),
        expected_revision: view.revision,
    }
}

#[tokio::test]
async fn campaign_reopens_and_gates_writes_until_reset() {
    let mut f = Fixture::new().await;
    let original = copy::fingerprints(&f.root, true).unwrap();
    let started = f.start().await;
    let trial = started.current_trial.as_ref().unwrap();
    assert_eq!(trial.enabled_paths.len(), 3);
    assert!(f.root.join(".dmc/bisect.json").is_file());
    let paths = FsPaths::from_roots(f.temp.path().join("app"), &f.data);
    drop(f.core);
    f.core = AppCore::open(paths).unwrap();
    assert_eq!(
        f.core
            .bisect_status(&f.clone_id)
            .await
            .unwrap()
            .current_trial
            .unwrap()
            .trial_id,
        trial.trial_id
    );
    assert_eq!(
        f.core
            .toggle_clone_mod("pack", &f.clone_id, "alpha.jar", false)
            .await
            .unwrap_err()
            .code,
        ErrorCode::BisectActive
    );
    assert_eq!(
        f.core
            .workspace_write_clone("pack", &f.clone_id, "config/example.txt", "new")
            .await
            .unwrap_err()
            .code,
        ErrorCode::BisectActive
    );
    let apply: CloneApplyRequest =
        serde_json::from_value(serde_json::json!({"clone_id":f.clone_id})).unwrap();
    assert_eq!(
        f.core.apply_instance_clone(apply).await.unwrap_err().code,
        ErrorCode::BisectActive
    );
    assert_eq!(
        f.core.bisect_status("pack").await.unwrap_err().code,
        ErrorCode::SandboxViolation
    );
    f.run("failed", CRASH, 1).await;
    let req = record_req(&started, "failed");
    let mut stale = req.clone();
    stale.trial_id = "other_trial".into();
    assert!(f.core.bisect_record(stale, None).await.is_err());
    assert!(f
        .core
        .bisect_record(record_req(&started, "baseline"), None)
        .await
        .is_err());
    fs::write(f.root.join("options.txt"), b"external change").unwrap();
    assert!(f.core.bisect_record(req.clone(), None).await.is_err());
    fs::remove_file(f.root.join("options.txt")).unwrap();
    let advanced = f.core.bisect_record(req.clone(), None).await.unwrap();
    assert_eq!(
        advanced.receipt.as_ref().unwrap().outcome,
        TrialOutcome::Reproduced
    );
    let replay = f.core.bisect_record(req, None).await.unwrap();
    assert!(!replay.changed);
    assert_eq!(replay.revision, advanced.revision);
    assert_eq!(replay.receipt.unwrap().outcome, TrialOutcome::Reproduced);
    assert_eq!(
        f.core
            .bisect_reset(reset_req(&started))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    let reset = f.core.bisect_reset(reset_req(&advanced)).await.unwrap();
    assert_eq!(reset.phase, BisectPhase::Idle);
    assert_eq!(copy::fingerprints(&f.root, true).unwrap(), original);
    assert!(!f.root.join(".dmc/bisect.json").exists());
    assert!(!f.data.join("instances/pack/.dmc/bisect.json").exists());
}

#[tokio::test]
async fn interrupted_rename_is_read_only_until_explicit_reset() {
    let f = Fixture::new().await;
    let original = copy::fingerprints(&f.root, true).unwrap();
    let started = f.start().await;
    let mut state = BisectStateV1::load(&f.root).unwrap().unwrap();
    state.pending = Some(state::PendingRename {
        old: state.enabled.clone(),
        new: state.original_enabled.clone(),
    });
    state.save(&f.root).unwrap();
    let first = state
        .original_enabled
        .difference(&state.enabled)
        .next()
        .unwrap();
    clone_io::rename_mod(&f.root, &format!("{first}.disabled"), first).unwrap();
    let interrupted = copy::fingerprints(&f.root, true).unwrap();
    assert_eq!(
        f.core.bisect_status(&f.clone_id).await.unwrap().phase,
        BisectPhase::RecoveryPending
    );
    assert_eq!(copy::fingerprints(&f.root, true).unwrap(), interrupted);
    assert!(launch_binding(&f.root, &interrupted).is_err());
    let untouched = f.root.join("mods/off.jar.disabled");
    fs::write(&untouched, b"drift").unwrap();
    assert_eq!(
        f.core
            .bisect_reset(reset_req(&started))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    fs::write(untouched, b"disabled").unwrap();
    f.core.bisect_reset(reset_req(&started)).await.unwrap();
    assert_eq!(copy::fingerprints(&f.root, true).unwrap(), original);
}

#[tokio::test]
async fn checks_baseline_ownership_drift_and_verified_player_binding() {
    let f = Fixture::new().await;
    assert!(f.core.bisect_start(f.request()).await.is_err());
    f.run("baseline", CRASH, 1).await;
    let mut wrong_clone = f.request();
    wrong_clone.clone_id = f.core.create_instance_clone("pack").await.unwrap().clone_id;
    assert!(f.core.bisect_start(wrong_clone).await.is_err());
    fs::write(f.root.join("options.txt"), b"drift").unwrap();
    assert!(f.core.bisect_start(f.request()).await.is_err());
    fs::remove_file(f.root.join("options.txt")).unwrap();
    let started = f.core.bisect_start(f.request()).await.unwrap();
    f.run("unclear", "process exited", 0).await;
    let req = record_req(&started, "unclear");
    let outcome = f.core.bisect_record(req, None).await.unwrap();
    assert_eq!(outcome.receipt.unwrap().outcome, TrialOutcome::Inconclusive);
    assert_eq!(outcome.revision, started.revision);
    f.run(
        "other",
        "[Render thread/ERROR] java.lang.ClassCastException: different failure",
        1,
    )
    .await;
    let req = record_req(&started, "other");
    let unrelated = f.core.bisect_record(req, None).await.unwrap();
    assert_eq!(
        unrelated.receipt.unwrap().outcome,
        TrialOutcome::Inconclusive
    );
    f.run("player", "controlled stop without readiness", 0)
        .await;
    let req = record_req(&started, "player");
    let wrong = record_req(&started, "unclear");
    let player =
        VerifiedPlayerObservation::from_verified_selection(wrong, TrialOutcome::NotReproduced);
    assert!(f
        .core
        .bisect_record(req.clone(), Some(player))
        .await
        .is_err());
    let player = VerifiedPlayerObservation::from_verified_selection(
        req.clone(),
        TrialOutcome::NotReproduced,
    );
    let advanced = f.core.bisect_record(req, Some(player)).await.unwrap();
    assert_eq!(advanced.revision, started.revision + 1);
    assert_eq!(
        advanced.receipt.unwrap().source,
        ObservationSource::VerifiedPlayer
    );
}

#[tokio::test]
async fn balanced_trials_keep_a_real_shared_provider_and_confirm_the_culprit() {
    let f = Fixture::new().await;
    let mut view = f.start().await;
    let mut narrowed_in = None;
    for i in 0..5 {
        assert!(f.root.join("mods/library.jar").is_file());
        let trial = view.current_trial.as_ref().expect("unconfirmed trial");
        assert!(trial
            .enabled_paths
            .iter()
            .any(|path| path == "mods/library.jar"));
        let culprit = f.root.join("mods/delta.jar").exists();
        let run = format!("trial_{i}");
        if culprit {
            f.run(&run, CRASH, 1).await;
        } else {
            f.run(&run, "[Render thread/INFO] main menu ready", 0).await;
        }
        let req = record_req(&view, &run);
        let status = f.core.bisect_status(&f.clone_id).await.unwrap();
        let expected = if culprit {
            TrialOutcome::Reproduced
        } else {
            TrialOutcome::NotReproduced
        };
        assert_eq!(
            status.current_trial.unwrap().observed_outcome,
            Some(expected)
        );
        view = f.core.bisect_record(req, None).await.unwrap();
        if view.remaining_suspects.len() == 1 && narrowed_in.is_none() {
            narrowed_in = Some(i + 1);
        }
        if view.phase == BisectPhase::Complete {
            break;
        }
    }
    assert_eq!(narrowed_in, Some(2));
    assert_eq!(view.remaining_suspects, ["mods/delta.jar"]);
    assert_eq!(
        view.verdict,
        Some(crate::content::bisect::BisectVerdict::Confirmed)
    );
    assert_eq!(
        f.core.bisect_reset(reset_req(&view)).await.unwrap().phase,
        BisectPhase::Idle
    );
}

#[tokio::test]
async fn occupied_destination_is_rejected_before_journaling_or_renaming() {
    let f = Fixture::new().await;
    let view = f.start().await;
    let state = BisectStateV1::load(&f.root).unwrap().unwrap();
    let disabled: Vec<_> = state.original_enabled.difference(&state.enabled).collect();
    assert!(disabled.len() >= 2);
    let last = disabled.last().unwrap();
    let mods = f.root.join("mods");
    let name = last.strip_prefix("mods/").unwrap();
    f.core.bisect_reset(reset_req(&view)).await.unwrap();
    if mods.join("LIBRARY.jar").try_exists().unwrap() {
        fs::write(
            mods.join(format!("{}.disabled", name.to_ascii_uppercase())),
            b"existing",
        )
        .unwrap();
    } else {
        // On case-sensitive volumes use a directory invisible to the file fingerprint map.
        fs::create_dir(mods.join(format!("{name}.disabled"))).unwrap();
    }
    f.run("with_collision", CRASH, 1).await;
    let before = copy::fingerprints(&f.root, true).unwrap();
    let journal = f.root.join(".dmc/bisect.json");
    let mut req = f.request();
    req.baseline_run_id = "with_collision".into();
    assert_eq!(
        f.core.bisect_start(req).await.unwrap_err().code,
        ErrorCode::Conflict
    );
    assert!(!journal.try_exists().unwrap());
    assert_eq!(copy::fingerprints(&f.root, true).unwrap(), before);
}
