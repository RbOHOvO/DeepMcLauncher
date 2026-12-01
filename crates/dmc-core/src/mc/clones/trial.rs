//! 试跑启动指纹、退出验真与失败登记清理。

use std::{collections::BTreeMap, path::Path};

use super::bisect::{
    fingerprint, launch_binding, ObservationSource, TrialExitKind, TrialObservation,
};
use crate::content::crash::{trial_groups, GroupedDiagnostics};
use crate::security::Redactor;
use crate::storage::{validate_id, AppDb, InstanceLockManager};
use crate::types::RunState;
use crate::{DmcError, DmcResult};

use super::{blocking, copy, load_state, save_state, validate_clone_id, CloneMeta, CloneState};

/// 在副本试启动前采样玩家文件与配置指纹，供进程退出时验真是否事后篡改。
pub(crate) fn snapshot_clone_fingerprints(
    data_root: &Path,
    clone_id: &str,
) -> DmcResult<BTreeMap<String, String>> {
    let (root, _) = load_state(data_root, clone_id)?;
    copy::fingerprints(&root, true)
}

/// 在副本锁内登记本次试启动的 `run_id` 与启动时刻文件指纹，清除旧验证标。
pub(crate) fn record_pending_trial(
    data_root: &Path,
    instance_id: &str,
    clone_id: &str,
    run_id: &str,
    launch_fingerprints: BTreeMap<String, String>,
) -> DmcResult<()> {
    validate_id(run_id)?;
    let (root, mut state) = load_state(data_root, clone_id)?;
    if state.meta.source_instance_id != instance_id {
        return Err(DmcError::sandbox_violation("副本不属于指定实例。"));
    }
    state.pending_binding = launch_binding(&root, &launch_fingerprints)?;
    state.last_observation = None;
    state.pending_trial_run_id = Some(run_id.to_owned());
    state.launch_fingerprints = Some(launch_fingerprints);
    state.verified_fingerprints = None;
    state.meta.trial_verified = false;
    save_state(&root, &state)
}

/// 在副本锁内将全部文件哈希与持久化放入阻塞池，严验退出码/受控停机、防旧运行重放与启动时刻指纹一致。
pub async fn mark_trial_verified(
    data_root: &Path,
    clone_id: &str,
    run_id: &str,
    db: &AppDb,
) -> DmcResult<CloneMeta> {
    let meta = settle_trial(data_root, clone_id, run_id, db, Redactor::default()).await?;
    if db
        .get_run(run_id)?
        .is_some_and(|r| r.exit_code != Some(0) && !r.stopped_by_user)
    {
        return Err(DmcError::invalid_params(
            "副本试启动非正常退出，无法标记为已验证。",
        ));
    }
    Ok(meta)
}

/// Capture a tracked exit, including failures, under the same lock as trial verification.
pub(crate) async fn settle_trial(
    data_root: &Path,
    clone_id: &str,
    run_id: &str,
    db: &AppDb,
    redactor: Redactor,
) -> DmcResult<CloneMeta> {
    validate_id(run_id)?;
    validate_clone_id(clone_id)?;
    let guard = InstanceLockManager.acquire_for_clone(clone_id, db).await?;
    let run = db.get_run(run_id)?;
    let latest_run_id = db.latest_clone_run_id(clone_id)?;
    let (data_root, clone_id, run_id) =
        (data_root.to_owned(), clone_id.to_owned(), run_id.to_owned());
    blocking(move || {
        let _guard = guard;
        let (root, mut state) = load_state(&data_root, &clone_id)?;
        let run = run
            .filter(|run| {
                run.is_clone
                    && run.clone_id.as_deref() == Some(clone_id.as_str())
                    && run.instance_id == state.meta.source_instance_id
                    && run.state == RunState::Exited
                    && run.pid.is_some()
            })
            .ok_or_else(|| DmcError::invalid_params("运行记录不是此副本已结束的试启动。"))?;
        let passed_exit = run.exit_code == Some(0) || run.stopped_by_user;
        let current = copy::fingerprints(&root, true)?;
        if state.consumed_trial_run_ids.contains(&run_id)
            || state.meta.last_trial_run_id.as_deref() == Some(run_id.as_str())
        {
            if state.meta.last_trial_run_id.as_deref() != Some(run_id.as_str())
                || latest_run_id.as_deref() != Some(run_id.as_str())
            {
                return Err(DmcError::invalid_params(
                    "不能复用已消费的历史试启动记录验证后续改动。",
                ));
            }
            let still_valid = state.verified_fingerprints.as_ref() == Some(&current);
            if state.meta.trial_verified != still_valid {
                state.meta.trial_verified = still_valid;
                if !still_valid {
                    state.verified_fingerprints = None;
                }
                save_state(&root, &state)?;
            }
            return Ok(state.meta);
        }
        if latest_run_id.as_deref() != Some(run_id.as_str()) {
            return Err(DmcError::invalid_params("只能核验该副本最近一次试启动。"));
        }
        if state.pending_trial_run_id.as_deref() == Some(&run_id) {
            let launch = state
                .launch_fingerprints
                .as_ref()
                .ok_or_else(|| DmcError::conflict("Missing registered launch fingerprints"))?;
            let evidence = trial_groups(&root, &run, &redactor).unwrap_or_else(|err| {
                tracing::warn!(code = %err.code, "Trial log evidence unavailable");
                GroupedDiagnostics {
                    partial: true,
                    ..Default::default()
                }
            });
            let target = super::bisect::target_signature(&root)?;
            let evidence_signature = evidence
                .groups
                .iter()
                .find(|g| Some(&g.signature) == target.as_ref())
                .or_else(|| evidence.groups.first())
                .map(|g| g.signature.clone());
            let reached_milestone = evidence.reached_milestone.filter(|_| !evidence.partial);
            let observation_source = if evidence_signature.is_some() || reached_milestone.is_some()
            {
                ObservationSource::RunLog
            } else {
                ObservationSource::TrackedExit
            };
            state.last_observation = Some(TrialObservation {
                run_id: run_id.clone(),
                clone_id,
                trial_id: state.pending_binding.as_ref().map(|b| b.trial_id.clone()),
                mask_digest: state
                    .pending_binding
                    .as_ref()
                    .map(|b| b.mask_digest.clone()),
                launch_fingerprint: fingerprint(launch),
                fingerprints_unchanged: *launch == current,
                evidence_complete: !evidence.partial,
                exit_kind: match (run.stopped_by_user, run.exit_code) {
                    (true, _) => TrialExitKind::ControlledStop,
                    (false, Some(0)) => TrialExitKind::Clean,
                    (false, Some(_)) => TrialExitKind::Failed,
                    (false, None) => TrialExitKind::Unknown,
                },
                evidence_signature,
                reached_milestone,
                observation_source,
            });
            if !passed_exit {
                clear_trial_state(&mut state, Some(run_id));
                save_state(&root, &state)?;
                return Ok(state.meta);
            }
        }
        record_clone_trial_exit(&root, &mut state, run_id, current)?;
        Ok(state.meta)
    })
    .await
}

fn record_clone_trial_exit(
    root: &Path,
    state: &mut CloneState,
    run_id: String,
    current: BTreeMap<String, String>,
) -> DmcResult<()> {
    if state.pending_trial_run_id.as_deref() != Some(run_id.as_str()) {
        if state.meta.trial_verified || state.pending_trial_run_id.is_some() {
            clear_trial_state(state, Some(run_id));
            save_state(root, state)?;
        }
        return Err(DmcError::invalid_params("运行记录缺少匹配的试启动登记。"));
    }
    let matches_launch = state.launch_fingerprints.as_ref() == Some(&current);
    clear_trial_state(state, Some(run_id.clone()));
    if matches_launch {
        stamp_verified(state, run_id, current);
    }
    save_state(root, state)
}

/// 拉起进程失败时撤销同一次预登记，避免把失败启动留作有效试跑。
pub(crate) fn cancel_pending_trial(
    data_root: &Path,
    clone_id: &str,
    run_id: &str,
) -> DmcResult<()> {
    let (root, mut state) = load_state(data_root, clone_id)?;
    if state.pending_trial_run_id.as_deref() == Some(run_id) {
        clear_trial_state(&mut state, None);
        save_state(&root, &state)?;
    }
    Ok(())
}

fn clear_trial_state(state: &mut CloneState, consumed: Option<String>) {
    state.pending_binding = None;
    state.pending_trial_run_id = None;
    state.launch_fingerprints = None;
    state.verified_fingerprints = None;
    state.meta.trial_verified = false;
    if let Some(run_id) = consumed {
        state.consumed_trial_run_ids.insert(run_id);
    }
}

fn stamp_verified(state: &mut CloneState, run_id: String, current: BTreeMap<String, String>) {
    state.verified_fingerprints = Some(current);
    state.meta.trial_verified = true;
    state.meta.last_trial_run_id = Some(run_id);
}
