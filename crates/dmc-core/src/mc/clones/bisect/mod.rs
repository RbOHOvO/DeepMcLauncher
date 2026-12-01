//! Clone-only dependency bisection with tracked evidence and recoverable on-disk masks.

mod observation;
mod state;
#[cfg(test)]
mod tests;
mod transaction;

use std::path::Path;
use ulid::Ulid;

use super::{copy, inspect_request, load_state, save_state, CloneState};
use crate::content::{
    bisect::BisectPlanner,
    inspector::{inspect_instance, RequiredProviderGraph},
};
use crate::mc::SharedPool;
use crate::storage::{clone_io, validate_id, AppDb};
use crate::{DmcError, DmcResult, ErrorCode, InstanceConfig, RunState};
pub(crate) use observation::fingerprint;
pub use observation::{
    ObservationReceipt, ObservationSource, TrialBinding, TrialExitKind, TrialObservation,
    TrialOutcome, VerifiedPlayerObservation,
};
pub use state::{
    BisectPhase, BisectRecordRequest, BisectResetRequest, BisectStartRequest, BisectStateV1,
    BisectTrial, BisectView, CampaignOwner,
};
use state::{Files, Mask};

/// Retrieve the current campaign signature when settling a run with competing diagnostics.
pub(crate) fn target_signature(root: &Path) -> DmcResult<Option<String>> {
    Ok(BisectStateV1::load(root)?.and_then(|state| state.baseline.evidence_signature))
}

/// Gate ordinary clone mutations at the final locked commit.
pub(crate) fn require_inactive(root: &Path) -> DmcResult<()> {
    if BisectStateV1::load(root)?.is_some() {
        return Err(DmcError::new(
            ErrorCode::BisectActive,
            "请先重置副本上的二分任务。",
        ));
    }
    Ok(())
}

/// Bind only an intact, settled mask to a newly registered process.
pub(crate) fn launch_binding(root: &Path, files: &Files) -> DmcResult<Option<TrialBinding>> {
    let Some(state) = BisectStateV1::load(root)? else {
        return Ok(None);
    };
    if state.pending.is_some() {
        return Err(DmcError::conflict("副本二分事务需要恢复。"));
    }
    transaction::observed_mask(&state, files)?;
    let trial_id = state
        .trial_id
        .ok_or_else(|| DmcError::conflict("二分任务已结束，请先重置。"))?;
    Ok(Some(TrialBinding {
        trial_id,
        mask_digest: mask_digest(&state.enabled),
    }))
}

fn mask_digest(mask: &Mask) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for path in mask {
        hash.update((path.len() as u64).to_be_bytes());
        hash.update(path.as_bytes());
    }
    hex::encode(hash.finalize())
}

fn load_campaign(root: &Path, clone: &CloneState) -> DmcResult<BisectStateV1> {
    BisectStateV1::load(root)?
        .filter(|state| state.source_instance_id == clone.meta.source_instance_id)
        .ok_or_else(|| DmcError::conflict("此副本没有匹配的二分任务。"))
}

fn tracked_observation(
    db: &AppDb,
    clone: &CloneState,
    run_id: &str,
    files: &Files,
) -> DmcResult<TrialObservation> {
    validate_id(run_id)?;
    let run = db
        .get_run(run_id)?
        .filter(|r| {
            r.is_clone
                && r.clone_id.as_ref() == Some(&clone.meta.clone_id)
                && r.instance_id == clone.meta.source_instance_id
                && r.state == RunState::Exited
                && r.pid.is_some()
        })
        .ok_or_else(|| DmcError::invalid_params("运行必须属于此副本且已经退出。"))?;
    if db.latest_clone_run_id(&clone.meta.clone_id)?.as_deref() != Some(run_id) {
        return Err(DmcError::conflict("运行记录已过期。"));
    }
    clone
        .last_observation
        .as_ref()
        .filter(|obs| {
            obs.run_id == run.run_id
                && obs.clone_id == clone.meta.clone_id
                && obs.fingerprints_unchanged
                && obs.launch_fingerprint == fingerprint(files)
        })
        .cloned()
        .ok_or_else(|| DmcError::conflict("运行缺少与当前文件指纹匹配的退出观测。"))
}

pub(crate) fn start(data: &Path, db: &AppDb, req: BisectStartRequest) -> DmcResult<BisectView> {
    let (root, clone) = load_state(data, &req.clone_id)?;
    require_inactive(&root)?;
    if let Some(owner) = &req.owner {
        validate_id(&owner.session_id)?;
        validate_id(&owner.branch_id)?;
    }
    let original_files = copy::fingerprints(&root, true)?;
    let baseline = tracked_observation(db, &clone, &req.baseline_run_id, &original_files)?;
    if baseline
        .evidence_signature
        .as_deref()
        .is_none_or(str::is_empty)
        || baseline.trial_id.is_some()
    {
        return Err(DmcError::invalid_params(
            "基线运行必须在完整副本上复现并留下可识别的证据。",
        ));
    }
    let (original_enabled, planner) = inspect_candidates(
        data,
        &root,
        &clone.meta.source_instance_id,
        &original_files,
        &req,
    )?;
    let mut state = BisectStateV1 {
        schema_version: 1,
        clone_id: req.clone_id,
        source_instance_id: clone.meta.source_instance_id,
        campaign_id: Ulid::new().to_string(),
        owner: req.owner,
        revision: 1,
        baseline,
        original_files,
        enabled: original_enabled.clone(),
        original_enabled,
        planner,
        trial_id: None,
        pending: None,
        receipts: vec![],
    };
    // Scanning may take time. Recheck the fingerprints before changing the first mask.
    let current = copy::fingerprints(&root, true)?;
    plan_next(&root, &mut state, &current)?;
    Ok(state.view(true, None))
}

fn inspect_candidates(
    data: &Path,
    root: &Path,
    source_instance_id: &str,
    original_files: &Files,
    req: &BisectStartRequest,
) -> DmcResult<(Mask, BisectPlanner)> {
    let bytes = clone_io::read_config(root)?;
    let config: InstanceConfig = toml::from_str(
        std::str::from_utf8(&bytes)
            .map_err(|_| DmcError::invalid_params("版本配置必须为 UTF-8。"))?,
    )?;
    config.validate()?;
    if config.id != source_instance_id {
        return Err(DmcError::sandbox_violation("副本配置与来源不匹配。"));
    }
    let request = inspect_request(&SharedPool::from_data_root(data), root, config)?;
    let report = inspect_instance(&request)?;
    let original_enabled = report
        .outer_jars
        .iter()
        .map(|jar| format!("mods/{}", jar.source.file_name))
        .collect::<Mask>();
    transaction::validate_original(original_files, &original_enabled)?;
    let planner = BisectPlanner::new(
        RequiredProviderGraph::new(request.loader, &report),
        &req.suspect_paths,
        &req.pin_paths,
    )?;
    Ok((original_enabled, planner))
}

fn plan_next(root: &Path, state: &mut BisectStateV1, files: &Files) -> DmcResult<()> {
    transaction::observed_mask(state, files)?;
    if let Some(next) = state.planner.next_trial() {
        state.trial_id = Some(Ulid::new().to_string());
        transaction::apply_mask(root, state, next, files, false)
    } else {
        state.trial_id = None;
        state.save(root)
    }
}

fn prior_receipt(
    state: &BisectStateV1,
    clone: &CloneState,
    request: &BisectRecordRequest,
) -> Option<BisectView> {
    let receipt = state.receipts.iter().find(|r| r.request == *request)?;
    let mut view = state.view(false, clone.last_observation.as_ref());
    view.receipt = Some(receipt.clone());
    Some(view)
}

/// Replaying an already committed record remains read-only during the following launch.
pub(crate) fn replay_receipt(
    data: &Path,
    request: &BisectRecordRequest,
) -> DmcResult<Option<BisectView>> {
    let (root, clone) = load_state(data, &request.clone_id)?;
    Ok(BisectStateV1::load(&root)?.and_then(|s| prior_receipt(&s, &clone, request)))
}

pub(crate) fn record(
    data: &Path,
    db: &AppDb,
    req: BisectRecordRequest,
    player: Option<VerifiedPlayerObservation>,
) -> DmcResult<BisectView> {
    let (root, clone) = load_state(data, &req.clone_id)?;
    let mut state = load_campaign(&root, &clone)?;
    if let Some(view) = prior_receipt(&state, &clone, &req) {
        return Ok(view);
    }
    state.check_revision(&req.campaign_id, req.expected_revision)?;
    if state.trial_id.as_deref() != Some(&req.trial_id) || state.pending.is_some() {
        return Err(DmcError::conflict("此二分试跑已失效或需要恢复。"));
    }
    let current = copy::fingerprints(&root, true)?;
    transaction::observed_mask(&state, &current)?;
    let exit = tracked_observation(db, &clone, &req.trial_run_id, &current)?;
    if exit.trial_id != state.trial_id || exit.mask_digest != Some(mask_digest(&state.enabled)) {
        return Err(DmcError::conflict("此次试跑的启用列表或标识不匹配。"));
    }
    let receipt = observation::classify(&state.baseline, exit, req, player)?;
    let outcome = receipt.outcome;
    state.receipts.push(receipt.clone());
    if outcome == TrialOutcome::Inconclusive {
        // Preserve this trial and its revision so another run can collect stronger evidence.
        state.save(&root)?;
    } else {
        state
            .planner
            .record(&state.enabled, outcome == TrialOutcome::Reproduced);
        state.revision = state
            .revision
            .checked_add(1)
            .ok_or_else(|| DmcError::conflict("修订号溢出。"))?;
        plan_next(&root, &mut state, &current)?;
    }
    let mut view = state.view(true, clone.last_observation.as_ref());
    view.receipt = Some(receipt);
    Ok(view)
}

pub(crate) fn status(data: &Path, clone_id: &str) -> DmcResult<BisectView> {
    let (root, clone) = load_state(data, clone_id)?;
    let Some(state) = BisectStateV1::load(&root)? else {
        return Ok(BisectView::idle(clone_id, false));
    };
    let mut view = state.view(false, clone.last_observation.as_ref());
    if let Some(trial) = view.current_trial.as_mut() {
        if clone
            .pending_binding
            .as_ref()
            .is_some_and(|binding| binding.trial_id == trial.trial_id)
        {
            trial.run_id.clone_from(&clone.pending_trial_run_id);
        }
    }
    Ok(view)
}

pub(crate) fn reset(data: &Path, req: BisectResetRequest) -> DmcResult<BisectView> {
    let (root, mut clone) = load_state(data, &req.clone_id)?;
    let mut state = load_campaign(&root, &clone)?;
    state.check_revision(&req.campaign_id, req.expected_revision)?;
    let current = copy::fingerprints(&root, true)?;
    let original = state.original_enabled.clone();
    transaction::apply_mask(&root, &mut state, original, &current, true)?;
    clone.meta.trial_verified = false;
    clone.meta.last_trial_run_id = None;
    clone.verified_fingerprints = None;
    clone.launch_fingerprints = None;
    clone.pending_trial_run_id = None;
    clone.pending_binding = None;
    clone.last_observation = None;
    save_state(&root, &clone)?;
    clone_io::remove_bisect(&root)?;
    Ok(BisectView::idle(&req.clone_id, true))
}
