//! Versioned campaign journal, request contracts, and read-only views.

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use super::{ObservationReceipt, TrialObservation, TrialOutcome};
use crate::content::bisect::{BisectPlanner, BisectVerdict};
use crate::storage::clone_io;
use crate::{DmcError, DmcResult};

pub(super) type Mask = BTreeSet<String>;
pub(super) type Files = BTreeMap<String, String>;

/// Optional owner supplied by the trusted caller for session/branch reconciliation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CampaignOwner {
    pub session_id: String,
    pub branch_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BisectStartRequest {
    pub clone_id: String,
    pub baseline_run_id: String,
    #[serde(skip)]
    pub owner: Option<CampaignOwner>,
    #[serde(default)]
    pub suspect_paths: Vec<String>,
    #[serde(default)]
    pub pin_paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BisectRecordRequest {
    pub clone_id: String,
    pub campaign_id: String,
    pub expected_revision: u64,
    pub trial_id: String,
    pub trial_run_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BisectResetRequest {
    pub clone_id: String,
    pub campaign_id: String,
    pub expected_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BisectPhase {
    Idle,
    AwaitingTrial,
    Complete,
    RecoveryPending,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BisectTrial {
    pub trial_id: String,
    pub enabled_paths: Vec<String>,
    pub disabled_paths: Vec<String>,
    pub run_id: Option<String>,
    /// Captured exit and derived outcome, allowing the host to request feedback before recording.
    pub observation: Option<TrialObservation>,
    pub observed_outcome: Option<TrialOutcome>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BisectView {
    pub clone_id: String,
    pub campaign_id: Option<String>,
    pub owner: Option<CampaignOwner>,
    pub revision: u64,
    pub phase: BisectPhase,
    pub changed: bool,
    pub pending_recovery: bool,
    pub current_trial: Option<BisectTrial>,
    pub pinned_dependencies: Vec<String>,
    pub remaining_suspects: Vec<String>,
    pub estimated_remaining_trials: Option<usize>,
    pub last_observation: Option<ObservationReceipt>,
    /// Receipt for this particular record request, including idempotent replays.
    pub receipt: Option<ObservationReceipt>,
    pub verdict: Option<BisectVerdict>,
}

impl BisectView {
    pub(super) fn idle(clone_id: &str, changed: bool) -> Self {
        Self {
            clone_id: clone_id.into(),
            campaign_id: None,
            owner: None,
            revision: 0,
            phase: BisectPhase::Idle,
            changed,
            pending_recovery: false,
            current_trial: None,
            pinned_dependencies: vec![],
            remaining_suspects: vec![],
            estimated_remaining_trials: None,
            last_observation: None,
            receipt: None,
            verdict: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct PendingRename {
    pub old: Mask,
    pub new: Mask,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BisectStateV1 {
    pub(super) schema_version: u32,
    pub(super) clone_id: String,
    pub(super) source_instance_id: String,
    pub(super) campaign_id: String,
    pub(super) owner: Option<CampaignOwner>,
    pub(super) revision: u64,
    pub(super) baseline: TrialObservation,
    /// Includes instance.toml and all files covered by the launch fingerprint.
    pub(super) original_files: Files,
    pub(super) original_enabled: Mask,
    pub(super) enabled: Mask,
    pub(super) trial_id: Option<String>,
    pub(super) planner: BisectPlanner,
    pub(super) pending: Option<PendingRename>,
    pub(super) receipts: Vec<ObservationReceipt>,
}

const MAX_BYTES: u64 = 16 * 1024 * 1024;

impl BisectStateV1 {
    pub(super) fn load(root: &Path) -> DmcResult<Option<Self>> {
        let Some(bytes) = clone_io::read_bisect(root, MAX_BYTES)? else {
            return Ok(None);
        };
        let state: Self = serde_json::from_slice(&bytes)?;
        if state.schema_version != 1
            || root.file_name().and_then(|n| n.to_str()) != Some(&state.clone_id)
        {
            return Err(DmcError::conflict("二分恢复记录与副本不匹配。"));
        }
        Ok(Some(state))
    }

    pub(super) fn save(&self, root: &Path) -> DmcResult<()> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(DmcError::invalid_params("二分记录超过容量上限。"));
        }
        clone_io::write_bisect(root, &bytes)
    }

    pub(super) fn check_revision(&self, id: &str, revision: u64) -> DmcResult<()> {
        if self.campaign_id != id || self.revision != revision {
            return Err(DmcError::conflict("二分任务或修订号已经改变。"));
        }
        Ok(())
    }

    pub(super) fn view(&self, changed: bool, last_exit: Option<&TrialObservation>) -> BisectView {
        let exit = last_exit.filter(|obs| self.trial_id.is_some() && obs.trial_id == self.trial_id);
        let current_trial = self.trial_id.as_ref().map(|id| BisectTrial {
            trial_id: id.clone(),
            enabled_paths: self.enabled.iter().cloned().collect(),
            disabled_paths: self
                .original_enabled
                .difference(&self.enabled)
                .cloned()
                .collect(),
            run_id: exit.map(|obs| obs.run_id.clone()),
            observation: exit.cloned(),
            observed_outcome: exit.map(|obs| obs.outcome_against(&self.baseline)),
        });
        let phase = if self.pending.is_some() {
            BisectPhase::RecoveryPending
        } else if current_trial.is_some() {
            BisectPhase::AwaitingTrial
        } else {
            BisectPhase::Complete
        };
        BisectView {
            clone_id: self.clone_id.clone(),
            campaign_id: Some(self.campaign_id.clone()),
            owner: self.owner.clone(),
            revision: self.revision,
            phase,
            changed,
            pending_recovery: self.pending.is_some(),
            current_trial,
            pinned_dependencies: self.planner.pinned_dependencies(),
            remaining_suspects: self.planner.remaining_suspects(),
            estimated_remaining_trials: self.planner.estimated_remaining_trials(),
            last_observation: self.receipts.last().cloned(),
            receipt: None,
            verdict: self.planner.verdict(),
        }
    }
}
