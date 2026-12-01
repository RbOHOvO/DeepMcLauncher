//! Evidence captured by tracked clone runs and feedback bound to one trial receipt.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

use super::BisectRecordRequest;
use crate::{DmcError, DmcResult};

/// Stable digest of all launch inputs covered by clone verification.
pub(crate) fn fingerprint(files: &BTreeMap<String, String>) -> String {
    let mut hash = Sha256::new();
    for (path, digest) in files {
        for component in [path, digest] {
            hash.update((component.len() as u64).to_be_bytes());
            hash.update(component.as_bytes());
        }
    }
    hex::encode(hash.finalize())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialBinding {
    pub trial_id: String,
    pub mask_digest: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrialExitKind {
    Clean,
    ControlledStop,
    Failed,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationSource {
    RunLog,
    TrackedExit,
    VerifiedPlayer,
}

/// Immutable evidence from the registered process's exit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialObservation {
    pub run_id: String,
    pub clone_id: String,
    pub trial_id: Option<String>,
    pub mask_digest: Option<String>,
    pub launch_fingerprint: String,
    pub fingerprints_unchanged: bool,
    #[serde(default)]
    pub evidence_complete: bool,
    pub exit_kind: TrialExitKind,
    pub evidence_signature: Option<String>,
    pub reached_milestone: Option<String>,
    pub observation_source: ObservationSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrialOutcome {
    Reproduced,
    NotReproduced,
    Inconclusive,
}

/// Input from the host's verified player-feedback channel. There is no wire deserializer.
#[derive(Debug)]
pub struct VerifiedPlayerObservation {
    request: BisectRecordRequest,
    outcome: TrialOutcome,
}

impl VerifiedPlayerObservation {
    /// Construct after validating a single human selection for this exact prompt.
    pub fn from_verified_selection(request: BisectRecordRequest, outcome: TrialOutcome) -> Self {
        Self { request, outcome }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ObservationReceipt {
    pub request: BisectRecordRequest,
    pub observation: TrialObservation,
    pub outcome: TrialOutcome,
    pub source: ObservationSource,
}

pub(super) fn classify(
    baseline: &TrialObservation,
    evidence: TrialObservation,
    request: BisectRecordRequest,
    player: Option<VerifiedPlayerObservation>,
) -> DmcResult<ObservationReceipt> {
    if player.as_ref().is_some_and(|p| p.request != request) {
        return Err(DmcError::conflict("玩家反馈与此次运行不匹配。"));
    }
    let mut source = evidence.observation_source;
    let mut outcome = evidence.outcome_against(baseline);
    if outcome == TrialOutcome::Inconclusive && evidence.evidence_signature.is_none() {
        if let Some(player) = player {
            source = ObservationSource::VerifiedPlayer;
            outcome = player.outcome;
        }
    }
    Ok(ObservationReceipt {
        request,
        observation: evidence,
        outcome,
        source,
    })
}

impl TrialObservation {
    /// An unrelated diagnostic or a stop without readiness cannot narrow the suspect set.
    pub fn outcome_against(&self, baseline: &TrialObservation) -> TrialOutcome {
        if !self.fingerprints_unchanged {
            return TrialOutcome::Inconclusive;
        }
        if self.evidence_signature.is_some()
            && self.evidence_signature == baseline.evidence_signature
        {
            TrialOutcome::Reproduced
        } else if self.evidence_signature.is_none()
            && self.evidence_complete
            && baseline.evidence_complete
            && baseline.exit_kind == TrialExitKind::Failed
            && baseline.reached_milestone.is_none()
            && self.reached_milestone.is_some()
            && matches!(
                self.exit_kind,
                TrialExitKind::Clean | TrialExitKind::ControlledStop
            )
        {
            TrialOutcome::NotReproduced
        } else {
            TrialOutcome::Inconclusive
        }
    }
}
