//! Enforce tool budgets before dispatch and account for settled batches before continuing.

use dmc_core::DmcResult;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::compaction::{LoopGuard, LoopStopReason};
use crate::diary::{FeedbackDecision, SessionDiary};
use crate::llm_sse::StreamToolCall;
use crate::runtime::{memory, workflow, AiWorkbench, HarnessMode, RunTurnStatus};
use crate::scheduler::{feedback, CrashRepair, ToolBatch, ToolBatchScheduler};
use crate::undo::TurnUndoTracker;

pub(super) enum AfterBatch {
    Continue,
    Summarize,
    Stop(RunTurnStatus),
}

pub(super) struct TurnTools<'a> {
    pub workbench: &'a AiWorkbench,
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub mode: HarnessMode,
    pub cancel: &'a CancellationToken,
    pub scheduler: ToolBatchScheduler,
    pub guard: LoopGuard,
    pub tracker: TurnUndoTracker,
    pub repair: Option<CrashRepair>,
}

impl TurnTools<'_> {
    pub(super) async fn dispatch(
        &mut self,
        calls: &[StreamToolCall],
        diary: &mut SessionDiary,
    ) -> DmcResult<AfterBatch> {
        // A batch that exceeds the budget must stay unpublished until the player approves it.
        while !self.guard.admits(calls.len()) {
            match self.ask(diary, LoopStopReason::SoftTurnLimit).await? {
                FeedbackDecision::Approved => self.guard.grant_extra_turns(30),
                FeedbackDecision::Cancelled => {
                    return Ok(AfterBatch::Stop(RunTurnStatus::Cancelled))
                }
                _ => return Ok(AfterBatch::Summarize),
            }
        }
        let batch = self
            .scheduler
            .run_harness_batch(
                ToolBatch {
                    session_id: self.session_id,
                    turn_id: self.turn_id,
                    calls,
                },
                diary,
                &mut self.tracker,
                self.cancel.clone(),
                self.repair.as_ref(),
                self.mode,
            )
            .await?;
        self.after_settlement(diary, calls, batch).await
    }

    async fn after_settlement(
        &mut self,
        diary: &mut SessionDiary,
        calls: &[StreamToolCall],
        batch: crate::scheduler::ToolBatchOutcome,
    ) -> DmcResult<AfterBatch> {
        if let Some(decision) = batch.stopped {
            return Ok(AfterBatch::Stop(
                if decision == FeedbackDecision::Cancelled {
                    RunTurnStatus::Cancelled
                } else {
                    RunTurnStatus::StoppedByFeedback(decision)
                },
            ));
        }
        // A real cancellation or denial in the batch takes precedence over MCP revocation.
        if batch.mcp_revoked {
            return Ok(AfterBatch::Stop(RunTurnStatus::StoppedNoProgress));
        }
        let failure = if batch.advanced_revision {
            None
        } else {
            memory::batch_failure(calls, &batch.results)?
        };
        let Some(reason) = self.guard.record_batch(calls.len(), failure) else {
            return Ok(AfterBatch::Continue);
        };
        Ok(match self.ask(diary, reason).await? {
            FeedbackDecision::Cancelled => AfterBatch::Stop(RunTurnStatus::Cancelled),
            _ if reason != LoopStopReason::SoftTurnLimit => {
                AfterBatch::Stop(RunTurnStatus::StoppedNoProgress)
            }
            FeedbackDecision::Approved => {
                self.guard.grant_extra_turns(30);
                AfterBatch::Continue
            }
            _ => AfterBatch::Summarize,
        })
    }

    async fn ask(
        &self,
        diary: &mut SessionDiary,
        reason: LoopStopReason,
    ) -> DmcResult<FeedbackDecision> {
        let card = workflow::circuit_breaker_card(reason);
        let request = feedback::make_request(self.session_id, self.turn_id, card);
        Ok(feedback::request(
            &self.workbench.core,
            &Mutex::new(diary),
            self.workbench.feedback.as_ref(),
            request,
            self.cancel,
        )
        .await?
        .decision)
    }
}
