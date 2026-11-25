//! 从宿主附带的运行记录建立崩溃排错副本约束。

use std::collections::BTreeSet;

use dmc_core::{AppCore, DmcError, DmcResult};
use serde_json::Value;

use super::RunTurnRequest;
use crate::diary::{DiaryEvent, SessionScope, ToolResultStatus};
use crate::llm_sse::StreamToolCall;
use crate::scheduler::CrashRepair;
use crate::tools::decode_tool_name;

/// 仅在宿主附带运行 ID 时开启排错模式。
pub(super) fn repair_context(
    core: &AppCore,
    request: &RunTurnRequest,
    events: &[DiaryEvent],
) -> DmcResult<Option<CrashRepair>> {
    let Some(run_id) = &request.attached_run_id else {
        return Ok(None);
    };
    dmc_core::storage::validate_id(run_id)?;
    let run = core.db()?.get_run(run_id)?;
    let instance_id = match &request.scope {
        SessionScope::Instance { instance_id } => {
            if run
                .as_ref()
                .is_some_and(|run| run.instance_id != *instance_id)
            {
                return Err(DmcError::sandbox_violation(
                    "附带的运行记录不属于当前实例。",
                ));
            }
            Some(instance_id.clone())
        }
        SessionScope::Global => run.as_ref().map(|run| run.instance_id.clone()),
    };
    let clone_ids = run
        .filter(|run| run.is_clone && Some(&run.instance_id) == instance_id.as_ref())
        .and_then(|run| run.clone_id)
        .into_iter()
        .collect();
    let mut repair = CrashRepair {
        instance_id,
        clone_ids,
    };
    bind_session_clones(&mut repair, events);
    Ok(Some(repair))
}

fn bind_session_clones(repair: &mut CrashRepair, events: &[DiaryEvent]) {
    let start = match events.first() {
        Some(DiaryEvent::SessionMeta {
            forked_from: Some(origin),
            ..
        }) => usize::try_from(origin.from_seq)
            .unwrap_or(usize::MAX)
            .saturating_add(1),
        _ => 0,
    };
    let mut calls = BTreeSet::new();
    for event in events.iter().skip(start) {
        match event {
            DiaryEvent::ToolCall {
                turn_id,
                call_id,
                call_index,
                tool_name,
                ..
            } if tool_name == "instance.clone" => {
                calls.insert((turn_id, call_id, call_index));
            }
            DiaryEvent::ToolResult {
                turn_id,
                call_id,
                call_index,
                ..
            } if calls.remove(&(turn_id, call_id, call_index)) => {
                bind_clone(repair, event);
            }
            _ => {}
        }
    }
}

/// 仅接受本次排错为源实例创建且成功结账的副本。
pub(super) fn bind_created_clones(
    repair: &mut CrashRepair,
    calls: &[StreamToolCall],
    results: &[DiaryEvent],
) {
    for (call, result) in calls.iter().zip(results) {
        if decode_tool_name(&call.name).as_deref() == Some("instance.clone") {
            bind_clone(repair, result);
        }
    }
}

fn bind_clone(repair: &mut CrashRepair, event: &DiaryEvent) {
    if let DiaryEvent::ToolResult {
        status: ToolResultStatus::Ok,
        content,
        ..
    } = event
    {
        if let Some(id) = content.get("clone_id").and_then(Value::as_str) {
            if content["source_instance_id"].as_str() == repair.instance_id.as_deref() {
                repair.clone_ids.insert(id.to_owned());
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/workflow.rs"]
mod tests;
