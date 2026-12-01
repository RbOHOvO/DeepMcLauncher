//! 结清单个调用的真实结果。始终在环境隔离、审批与读写屏障完成后记录状态。

use dmc_core::{security::RedactionExit, DmcResult};
use serde_json::{json, Value};

use super::{execute::Executed, feedback, mutation, params, BatchContext, ToolBatchScheduler};
use crate::diary::{now, redact_value, DiaryEvent, FeedbackDecision, ToolResultStatus};
use crate::llm_sse::StreamToolCall;

pub(super) type SettledCall = (DiaryEvent, Option<mutation::Receipt>, Option<String>);

impl ToolBatchScheduler {
    pub(super) async fn run_call(
        &self,
        turn: &BatchContext<'_>,
        call: &StreamToolCall,
        name: &str,
        target: DmcResult<params::Target>,
    ) -> SettledCall {
        let finished = if turn.cancel.is_cancelled() {
            Err(feedback::stopped_error(
                (*turn.stop.lock().await).unwrap_or(FeedbackDecision::Cancelled),
            ))
        } else {
            self.authorize_and_execute(turn, call, name, target).await
        };
        let (status, done) = classify_result(turn, finished).await;
        let mut content = done.value;
        let artifact_id = self
            .prepare_evidence(turn.session, name, status, done.detail, &mut content)
            .await;
        let synthetic = matches!(
            status,
            ToolResultStatus::Cancelled
                | ToolResultStatus::ApprovalDenied
                | ToolResultStatus::ApprovalTimeout
        );
        (
            DiaryEvent::ToolResult {
                turn_id: turn.turn.to_owned(),
                call_id: call.id.clone(),
                call_index: call.index,
                status,
                synthetic,
                content,
                artifact_id,
                created_at: now(),
            },
            done.mutation,
            done.interrupted_instance,
        )
    }

    async fn prepare_evidence(
        &self,
        session: &str,
        name: &str,
        status: ToolResultStatus,
        detail: Option<Value>,
        content: &mut Value,
    ) -> Option<String> {
        if redact_value(self.core.redactor(), RedactionExit::ToolResult, content).is_err() {
            *content = json!({"summary": "工具完成，无法安全展示原始结果"});
        }
        let artifact_id = if let Some(detail) = detail {
            super::evidence::store(&self.core, session, name, detail, content)
                .await
                .unwrap_or_else(|_| {
                    content["artifact_error"] = json!("完整证据无法外置");
                    None
                })
        } else {
            feedback::maybe_externalize(&self.core, session, name, status, content).await
        };
        if name == "mc.preflight" {
            super::evidence::bound_summary(content);
        }
        artifact_id
    }
}

async fn classify_result(
    turn: &BatchContext<'_>,
    result: DmcResult<Executed>,
) -> (ToolResultStatus, Executed) {
    match result {
        Ok(done) => {
            let status = if done.is_error {
                ToolResultStatus::Error
            } else {
                ToolResultStatus::Ok
            };
            (status, done)
        }
        Err(mut error) => {
            if let Some(decision) = feedback::decision_for_error(error.code) {
                let mut stop = turn.stop.lock().await;
                let cause = *stop.get_or_insert(decision);
                if decision == FeedbackDecision::Cancelled && cause != decision {
                    error = feedback::stopped_error(cause);
                }
                turn.cancel.cancel();
            }
            let status = feedback::error_status(error.code);
            (
                status,
                Executed::from_value(json!({"ok": false, "error": error}), None),
            )
        }
    }
}
