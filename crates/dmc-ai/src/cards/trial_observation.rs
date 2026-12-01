//! Single-choice player evidence for one immutable campaign revision, trial and exited run.

use dmc_core::mc::clones::bisect::{BisectRecordRequest, TrialOutcome};
use dmc_core::{DmcError, DmcResult};
use serde::{Deserialize, Serialize};

/// Immutable trial identity. The containing feedback request binds the session and turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialObservationCard {
    /// Exact clone, campaign, revision, trial and run presented to the player.
    #[serde(flatten)]
    pub trial: BisectRecordRequest,
    /// The three supported answers to whether the original symptom reproduced.
    pub choices: [TrialOutcome; 3],
}

impl TrialObservationCard {
    pub(crate) fn new(trial: BisectRecordRequest) -> Self {
        Self {
            trial,
            choices: [
                TrialOutcome::Reproduced,
                TrialOutcome::NotReproduced,
                TrialOutcome::Inconclusive,
            ],
        }
    }

    pub(crate) fn selection(items: Option<&[String]>) -> DmcResult<TrialOutcome> {
        let Some([item]) = items else {
            return Err(DmcError::invalid_params("请选择一个试跑结果。"));
        };
        match item.as_str() {
            "reproduced" => Ok(TrialOutcome::Reproduced),
            "not_reproduced" => Ok(TrialOutcome::NotReproduced),
            "inconclusive" => Ok(TrialOutcome::Inconclusive),
            _ => Err(DmcError::invalid_params("无效的试跑结果。")),
        }
    }
}
