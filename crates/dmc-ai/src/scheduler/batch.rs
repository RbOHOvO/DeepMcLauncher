//! Execute a journaled batch behind target barriers and commit outcomes in emission order.

use std::collections::BTreeSet;
use std::sync::{atomic::Ordering, Arc};

use dmc_core::{DmcError, DmcResult};
use futures_util::future::{join_all, FutureExt};
use tokio::sync::oneshot;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::settlement::SettledCall;
use super::{
    barrier, feedback, params, policy, policy_meta, BatchContext, ToolBatchOutcome,
    ToolBatchScheduler,
};
use crate::diary::{now, DiaryEvent, FeedbackDecision};
use crate::llm_sse::StreamToolCall;
use crate::undo::TurnUndoTracker;

impl ToolBatchScheduler {
    pub(super) async fn journal_calls<'a>(
        &'a self,
        turn: &BatchContext<'_>,
        calls: &[StreamToolCall],
        journal_ids: &[String],
    ) -> DmcResult<Vec<&'a str>> {
        let stream_names: Vec<_> = calls
            .iter()
            .map(|call| match self.tools.parameters(&call.name) {
                Some(_) => self.tools.tool_to_cmd[&call.name].as_str(),
                None => "<unknown_tool>",
            })
            .collect();
        {
            let mut diary = turn.diary.lock().await;
            // Unsafe aliases are discarded. The original calls remain available for execution.
            let provider_ids = calls
                .iter()
                .map(|call| {
                    let id = &call.id;
                    (id.len() <= 128
                        && !id.starts_with("dmcj_")
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                        && !crate::diary::str_needs_redaction(
                            self.core.redactor(),
                            dmc_core::security::RedactionExit::SessionJsonl,
                            id,
                        ))
                    .then(|| id.clone())
                })
                .collect();
            diary.append(&DiaryEvent::ToolBatchIds { provider_ids })?;
            let mut stored_ids = BTreeSet::new();
            for ((call, stream_name), journal_id) in
                calls.iter().zip(&stream_names).zip(journal_ids)
            {
                let safe_args =
                    policy_meta::sanitize_call_arguments_for_diary(stream_name, &call.arguments);
                let event = DiaryEvent::ToolCall {
                    turn_id: turn.turn.to_owned(),
                    call_id: journal_id.clone(),
                    call_index: call.index,
                    tool_name: self.tools.command_for_tool(&call.name),
                    arguments: safe_args,
                    created_at: now(),
                };
                let (_, persisted) = diary.append_record(&event)?;
                if persisted["call_id"] != *journal_id || !stored_ids.insert(journal_id) {
                    return Err(DmcError::invalid_params("工具日记标识冲突"));
                }
                feedback::push_stream_event(&self.core, turn.session, &event, stream_name);
            }
            diary.sync_data()?;
        }
        Ok(stream_names)
    }

    pub(super) async fn execute_batch(
        &self,
        turn: &BatchContext<'_>,
        calls: &[StreamToolCall],
        journal_ids: &[String],
        undo: &mut TurnUndoTracker,
    ) -> DmcResult<Vec<(DiaryEvent, Option<String>, bool)>> {
        let tracker = Mutex::new(undo);
        let queued = params::resolve_batch(Arc::clone(&self.core), &self.tools, calls)
            .await
            .unwrap_or_else(|error| {
                calls
                    .iter()
                    .map(|call| (self.tools.command_for_tool(&call.name), Err(error.clone())))
                    .collect()
            });
        // 同一目标的连续读共享前驱；写调用等待此前读写全部完成。跨目标调用独立推进。
        let dependencies =
            barrier::dependencies(queued.iter().zip(calls).map(|((name, target), call)| {
                let keys = target.as_ref().map_or(&[] as &[_], |t| &t.keys);
                (
                    keys,
                    policy::effective_access(&self.tools, name, &call.arguments),
                )
            }));
        let (senders, receivers): (Vec<_>, Vec<_>) = (0..queued.len())
            .map(|_| {
                let (tx, rx) = oneshot::channel();
                (tx, rx.shared())
            })
            .unzip();
        let scoped = self.for_ai_turn(turn);
        let jobs = calls.iter().zip(queued).zip(dependencies).zip(senders).map(
            |(((call, (name, target)), predecessors), finished)| {
                let scheduler = &scoped;
                let receivers = &receivers;
                let tracker = &tracker;
                async move {
                    tokio::select! {
                        biased;
                        () = turn.cancel.cancelled() => {}
                        _ = join_all(predecessors.into_iter().map(|i| receivers[i].clone())) => {}
                    }
                    let mut result = scheduler.run_call(turn, call, &name, target).await;
                    if let DiaryEvent::ToolResult { call_id, .. } = &mut result.0 {
                        call_id.clone_from(&journal_ids[call.index]);
                    }
                    let result = self
                        .commit_call(turn, tracker, result, super::is_mutating_call(call))
                        .await;
                    if result.is_err() {
                        turn.cancel.cancel();
                    }
                    feedback::push_settled(&self.core, turn.session, turn.turn, call.index);
                    let _ = finished.send(());
                    result
                }
            },
        );
        join_all(jobs).await.into_iter().collect()
    }

    pub(super) async fn commit_call(
        &self,
        turn: &BatchContext<'_>,
        tracker: &Mutex<&mut TurnUndoTracker>,
        (result, receipt, interrupted): SettledCall,
        mutating: bool,
    ) -> DmcResult<(DiaryEvent, Option<String>, bool)> {
        if !mutating && receipt.is_none() && interrupted.is_none() {
            return Ok((result, None, false));
        }
        let mut tracker = tracker.lock().await;
        let (changed, advanced) = if let Some(receipt) = receipt {
            let id = receipt.instance_id.clone();
            let advanced = receipt.advanced_revision();
            receipt.record(&self.core, &mut tracker).await;
            (Some(id), advanced)
        } else if let Some(id) = interrupted {
            tracker.interrupt(&id);
            (Some(id), true)
        } else {
            (None, false)
        };
        let anchor = changed
            .as_ref()
            .and_then(|id| tracker.turn_ref(id))
            .cloned();
        let mut diary = turn.diary.lock().await;
        diary.append(&DiaryEvent::ToolCommitted {
            result: Box::new(result.clone()),
            anchor,
        })?;
        diary.sync_data()?;
        Ok((result, changed, advanced))
    }

    // A revoked service cannot erase another call's committed write or undo anchor.
    pub(super) async fn settle_batch(
        &self,
        turn: &BatchContext<'_>,
        finished: Vec<(DiaryEvent, Option<String>, bool)>,
        stream_names: Vec<&str>,
        undo: &mut TurnUndoTracker,
        cancel: &CancellationToken,
    ) -> DmcResult<ToolBatchOutcome> {
        let mut diary = turn.diary.lock().await;
        let stopped = (*turn.stop.lock().await)
            .or_else(|| cancel.is_cancelled().then_some(FeedbackDecision::Cancelled));
        if let Some(decision) = stopped {
            feedback::record_batch_stop(&mut diary, turn.turn, decision)?;
        }
        let mut results = Vec::with_capacity(finished.len());
        let mut changed = BTreeSet::new();
        let mut advanced_revision = false;
        for ((result, instance, advanced), stream_name) in finished.into_iter().zip(stream_names) {
            changed.extend(instance);
            advanced_revision |= advanced;
            diary.append(&result)?;
            feedback::push_result(&self.core, turn.session, &result);
            feedback::push_stream_event(&self.core, turn.session, &result, stream_name);
            results.push(result);
        }
        for id in changed {
            if let Some(anchor) = undo.turn_ref(&id) {
                let event = DiaryEvent::TurnSnapshotRef(anchor.clone());
                diary.append(&event)?;
                feedback::push_result(&self.core, turn.session, &event);
                let can_undo = crate::undo::evaluate_can_undo(&self.core, anchor)
                    .await
                    .unwrap_or(false);
                crate::stream_events::publish_undo_anchor(
                    &self.core,
                    turn.session,
                    anchor,
                    can_undo,
                );
            }
        }
        Ok(ToolBatchOutcome {
            results,
            stopped,
            advanced_revision,
            mcp_revoked: turn.mcp_revoked.load(Ordering::Relaxed),
        })
    }
}
