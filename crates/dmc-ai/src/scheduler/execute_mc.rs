//! Execute native diagnostic and clone-only bisection tools with trusted branch and trial bindings.

use dmc_core::content::preflight::PreflightRequest;
use dmc_core::mc::clones::bisect::{
    BisectRecordRequest, BisectStartRequest, BisectView, CampaignOwner, TrialOutcome,
    VerifiedPlayerObservation,
};
use dmc_core::{DmcError, DmcResult};
use serde::Deserialize;
use serde_json::Value;

use super::{evidence, execute::Executed, feedback, BatchContext, ToolBatchScheduler};
use crate::cards::{AiCard, TrialObservationCard};

impl ToolBatchScheduler {
    pub(super) async fn preflight(
        &self,
        turn: &BatchContext<'_>,
        args: &Value,
    ) -> DmcResult<Executed> {
        let req = PreflightRequest::deserialize(args)?;
        let report = self.core.preflight(req, turn.cancel.clone()).await?;
        evidence::preflight(&report, args["run_id"].as_str())
    }

    pub(super) async fn bisect(
        &self,
        turn: &BatchContext<'_>,
        args: &Value,
    ) -> DmcResult<Executed> {
        let mut fields = args
            .as_object()
            .cloned()
            .ok_or_else(|| DmcError::invalid_params("无效的二分参数。"))?;
        let action = fields.remove("action").unwrap_or_default();
        let args = Value::Object(fields);
        let id = super::execute::text(&args, "clone_id");
        let view = self.core.bisect_status(id).await?;
        if view.campaign_id.is_some()
            && !view
                .owner
                .as_ref()
                .is_some_and(|o| o.session_id == turn.session && o.branch_id == turn.session)
        {
            return Err(DmcError::sandbox_violation(
                "此二分任务不属于当前会话分支。",
            ));
        }
        let result = match action.as_str() {
            Some("status") => view,
            Some("start") => {
                let mut req: BisectStartRequest = serde_json::from_value(args)?;
                req.owner = Some(CampaignOwner {
                    session_id: turn.session.into(),
                    branch_id: turn.session.into(),
                });
                self.core.bisect_start(req).await?
            }
            Some("reset") => {
                self.core
                    .bisect_reset(serde_json::from_value(args)?)
                    .await?
            }
            Some("record") => {
                self.record_trial(turn, &view, serde_json::from_value(args)?)
                    .await?
            }
            _ => return Err(DmcError::invalid_params("未知的二分操作。")),
        };
        evidence::bisect(&result)
    }

    async fn record_trial(
        &self,
        turn: &BatchContext<'_>,
        view: &BisectView,
        req: BisectRecordRequest,
    ) -> DmcResult<BisectView> {
        // The core idempotently commits even an inconclusive observation. Collect
        // human evidence before the first record, never ask again for its receipt.
        let player = if self.feedback.supports_trial_observations() && needs_player(view, &req) {
            let reply = self
                .ask(
                    turn,
                    AiCard::TrialObservation(TrialObservationCard::new(req.clone())),
                )
                .await?;
            feedback::require_approval(reply.decision)?;
            let outcome = TrialObservationCard::selection(reply.selected_items.as_deref())?;
            Some(VerifiedPlayerObservation::from_verified_selection(
                req.clone(),
                outcome,
            ))
        } else {
            None
        };
        if turn.cancel.is_cancelled() {
            return Err(DmcError::cancelled("二分结账尚未开始。"));
        }
        self.core.bisect_record(req, player).await
    }
}

fn needs_player(view: &BisectView, req: &BisectRecordRequest) -> bool {
    !view.pending_recovery
        && view.campaign_id.as_ref() == Some(&req.campaign_id)
        && view.revision == req.expected_revision
        && view
            .last_observation
            .as_ref()
            .is_none_or(|receipt| receipt.request != *req)
        && view.current_trial.as_ref().is_some_and(|trial| {
            trial.trial_id == req.trial_id
                && trial.run_id.as_ref() == Some(&req.trial_run_id)
                && trial.observed_outcome == Some(TrialOutcome::Inconclusive)
                && trial.observation.as_ref().is_some_and(|obs| {
                    obs.run_id == req.trial_run_id
                        && obs.fingerprints_unchanged
                        && obs.evidence_signature.is_none()
                })
        })
}
