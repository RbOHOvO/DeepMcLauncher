//! 从闭合历史提取进度及六项工作记忆，保留四个最近玩家轮次。

use std::collections::{BTreeMap, BTreeSet};

use dmc_core::{AppCore, DmcResult};
use serde_json::{json, Value};

use crate::compaction::{
    build_compaction_plan, replay_start, should_compact, ToolFailure, WorkingMemoryCard,
    KEEP_RECENT_USER_TURNS,
};
use crate::diary::{DiaryEvent, SessionScope, ToolResultStatus};
use crate::llm_sse::StreamToolCall;
use crate::scheduler::is_mutating_call;

/// 查找最近结账的目标进度，按批次内 `(turn_id, call_id, call_index)` 精确配对防复用 `call_id` 串台。
pub(crate) fn goal_progress(events: &[DiaryEvent]) -> Option<String> {
    let mut open = BTreeSet::new();
    let mut latest = None;
    for event in events {
        match event {
            DiaryEvent::UserInput { .. }
            | DiaryEvent::AssistantText { .. }
            | DiaryEvent::AssistantReasoning { .. } => open.clear(),
            DiaryEvent::ToolCall {
                turn_id,
                call_id,
                call_index,
                tool_name,
                ..
            } if tool_name == "goal.update" => {
                open.insert((turn_id.as_str(), call_id.as_str(), *call_index));
            }
            DiaryEvent::ToolResult {
                turn_id,
                call_id,
                call_index,
                content,
                status: ToolResultStatus::Ok,
                ..
            } if open.remove(&(turn_id.as_str(), call_id.as_str(), *call_index))
                && content.get("goal").is_some()
                && content.get("progress").is_some() =>
            {
                latest = Some(content.to_string());
            }
            _ => {}
        }
    }
    latest
}

/// 提取本步工具批次的无进展失败指纹：只要批次含 `Error` 且无实质写操作成功，即使混入只读或进度更新调用仍计入连续失败。
pub(crate) fn batch_failure(
    calls: &[StreamToolCall],
    results: &[DiaryEvent],
) -> DmcResult<Option<ToolFailure>> {
    let mut errors = Vec::new();
    for (call, result) in calls.iter().zip(results) {
        match result {
            DiaryEvent::ToolResult {
                status: ToolResultStatus::Error,
                content,
                ..
            } => {
                errors.push(json!({
                    "tool": call.name,
                    "arguments": call.arguments,
                    "code": content["error"]["code"],
                }));
            }
            DiaryEvent::ToolResult {
                status: ToolResultStatus::Ok,
                content,
                ..
            } if is_mutating_call(call) && reports_write_progress(call, content) => {
                return Ok(None);
            }
            _ => {}
        }
    }
    if errors.is_empty() {
        return Ok(None);
    }
    ToolFailure::new("batch", Value::Array(errors), "TOOL_FAILURE").map(Some)
}

fn reports_write_progress(call: &StreamToolCall, content: &Value) -> bool {
    if content.get("changed") == Some(&Value::Bool(false))
        || content.get("applied") == Some(&Value::Bool(false))
        || content.get("unchanged") == Some(&Value::Bool(true))
        || content.get("status").and_then(Value::as_str) == Some("unchanged")
        || content.as_str() == Some("unchanged")
    {
        return false;
    }

    let changed_flag = ["changed", "applied"]
        .iter()
        .any(|flag| content[*flag] == true);
    let changed_files = ["changed_paths", "applied_paths"].iter().any(|key| {
        content[*key]
            .as_array()
            .is_some_and(|paths| !paths.is_empty())
    });
    let changed_hash =
        content["after_sha256"].is_string() && content["after_sha256"] != content["before_sha256"];
    let created_resource = match crate::tools::decode_tool_name(&call.name).as_deref() {
        Some("instance.clone") => content["clone_id"].is_string(),
        Some("mc.launch") => content["run_id"].is_string(),
        Some("instance.discard_clone" | "mc.stop") => content.is_null(),
        _ => false,
    };
    changed_flag || changed_files || changed_hash || created_resource
}

/// 当上下文越过阈值时构造闭合检查点。
pub(super) fn maybe_compact(
    core: &AppCore,
    events: &[DiaryEvent],
    scope: &SessionScope,
    tokens: usize,
    window: usize,
) -> DmcResult<Option<DiaryEvent>> {
    if !should_compact(tokens, window) {
        return Ok(None);
    }
    let (start, old) = replay_start(events)?;
    let Some(keep) = events[start..]
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, event)| matches!(event, DiaryEvent::UserInput { .. }))
        .nth(KEEP_RECENT_USER_TURNS - 1)
        .map(|(index, _)| start + index)
    else {
        return Ok(None);
    };
    let current_instance = match scope {
        SessionScope::Instance { instance_id } => Some(instance_id.clone()),
        SessionScope::Global => None,
    };
    let active = core.db()?.list_non_exited_runs()?;
    let mut card = old.cloned().unwrap_or_else(|| WorkingMemoryCard {
        current_instance: current_instance.clone(),
        active_clone: None,
        active_runs: Vec::new(),
        core_problem_and_inspection: String::new(),
        tried_and_failed: Vec::new(),
        next_plan: "核对当前版本和副本状态后继续。".into(),
    });
    card.active_runs = active
        .iter()
        .filter(|run| {
            current_instance
                .as_ref()
                .is_none_or(|id| *id == run.instance_id)
        })
        .map(|run| run.run_id.clone())
        .collect();
    let mut names = BTreeMap::new();
    for event in &events[start..keep] {
        match event {
            DiaryEvent::UserInput { text, .. } => {
                names.clear();
                card.core_problem_and_inspection = clip(text);
            }
            DiaryEvent::AssistantReasoning { .. } => names.clear(),
            DiaryEvent::ToolCall {
                turn_id,
                call_id,
                call_index,
                tool_name,
                ..
            } => {
                names.insert(
                    (turn_id.as_str(), call_id.as_str(), *call_index),
                    tool_name.as_str(),
                );
            }
            DiaryEvent::ToolResult {
                turn_id,
                call_id,
                call_index,
                content,
                status,
                ..
            } if *status != ToolResultStatus::Ok => {
                let name = names
                    .remove(&(turn_id.as_str(), call_id.as_str(), *call_index))
                    .unwrap_or("工具");
                card.tried_and_failed
                    .push(format!("{name}：{}", clip(&content.to_string())));
            }
            DiaryEvent::ToolResult {
                turn_id,
                call_id,
                call_index,
                content,
                ..
            } => {
                let name = names.remove(&(turn_id.as_str(), call_id.as_str(), *call_index));
                if let Some(clone) = content.get("clone_id").and_then(Value::as_str) {
                    card.active_clone = Some(clone.to_owned());
                }
                if matches!(
                    name,
                    Some("instance.apply_clone" | "instance.discard_clone")
                ) {
                    card.active_clone = None;
                }
                if let Some(progress) = content.get("progress").and_then(Value::as_str) {
                    card.next_plan = clip(progress);
                }
            }
            DiaryEvent::AssistantText { text, .. } => {
                names.clear();
                if !text.is_empty() {
                    card.core_problem_and_inspection = clip(text);
                }
            }
            _ => {}
        }
    }
    if card.tried_and_failed.len() > 30 {
        card.tried_and_failed
            .drain(..card.tried_and_failed.len() - 30);
    }
    build_compaction_plan(events, card, KEEP_RECENT_USER_TURNS)
}

fn clip(text: &str) -> String {
    text.chars().take(600).collect()
}
