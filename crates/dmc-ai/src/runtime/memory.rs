//! 从闭合历史提取进度及六项工作记忆，保留四个最近玩家轮次。

use std::collections::{BTreeMap, BTreeSet};

use dmc_core::{AppCore, DmcResult};
use serde_json::{json, Value};

use crate::compaction::{build_compaction_plan, replay_start, ToolFailure, WorkingMemoryCard};
use crate::diary::{DiaryEvent, SessionScope, ToolResultStatus};
use crate::llm_sse::StreamToolCall;
use crate::scheduler::is_mutating_call;

/// 查找最近结账的目标进度，仅扫描最近压缩检查点之后并按 `(turn_id, call_id, call_index)` 精确配对。
pub(crate) fn goal_progress(events: &[DiaryEvent]) -> Option<String> {
    let start = replay_start(events).map_or(0, |(idx, _)| idx);
    let mut open = BTreeSet::new();
    let mut latest = None;
    for event in &events[start..] {
        match event {
            DiaryEvent::UserInput { .. }
            | DiaryEvent::AssistantText { .. }
            | DiaryEvent::AssistantReasoning { .. }
            | DiaryEvent::Compaction { .. } => open.clear(),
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
                latest = Some(content);
            }
            _ => {}
        }
    }
    latest.map(Value::to_string)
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
            } if call.name == "mod__bisect"
                && content["revision"].is_u64()
                && ((call.arguments["action"] == "record"
                    && (content["changed"] == false
                        || content["revision"] == call.arguments["expected_revision"]))
                    || (call.arguments["action"] == "status"
                        && content["current_trial"]["observed_outcome"].is_string())) =>
            {
                // Fresh inconclusive runs and receipt retries can have different run IDs.
                errors.push(
                    json!({"tool": "mod.bisect", "campaign_id": content["campaign_id"],
                    "revision":content["revision"], "code":"BISECT_NO_PROGRESS"}),
                );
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
    let mut errors: Vec<_> = errors
        .into_iter()
        .map(crate::tools::canonical_json)
        .collect();
    errors.sort_by_cached_key(Value::to_string);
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
        Some("instance.create") => content["id"].is_string(),
        Some("instance.update") => content["mutation_rev"].is_u64(),
        Some("mc.change_loader") => content["changed"] == true,
        Some("mc.install_instance") => content["downloaded_files"].as_u64().is_some_and(|n| n > 0),
        Some("mc.verify_instance") => {
            content["repaired_files"].as_u64().is_some_and(|n| n > 0)
                || content["downloaded_files"].as_u64().is_some_and(|n| n > 0)
        }
        Some("content.install") => {
            content["instance_id"].is_string()
                || content["instance"]["id"].is_string()
                || content["changed_paths"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
        }
        Some("launcher.invoke") => {
            !content.get("error").is_some_and(|e| !e.is_null())
                && content.get("changed") != Some(&Value::Bool(false))
        }
        Some("memory.save") => content["saved"] == true,
        _ => false,
    };
    changed_flag || changed_files || changed_hash || created_resource
}

/// 查找最近一步由模型供应商报告的真实输入 Token 数；遇到 `Compaction` 检查点立即止步，不读取压缩前旧值。
pub(crate) fn latest_prompt_tokens(events: &[DiaryEvent]) -> Option<usize> {
    for event in events.iter().rev() {
        match event {
            DiaryEvent::Compaction { .. } => return None,
            DiaryEvent::AssistantText {
                usage: Some(usage), ..
            } if usage.prompt_tokens > 0 => {
                return usize::try_from(usage.prompt_tokens).ok();
            }
            _ => {}
        }
    }
    None
}

/// 按需手动构造闭合检查点（供 `/compact` 指令直接调用，不消耗模型轮次）。
pub(crate) fn compact_now(
    core: &AppCore,
    events: &[DiaryEvent],
    scope: &SessionScope,
    keep_recent_user_turns: usize,
) -> DmcResult<Option<DiaryEvent>> {
    let keep_turns = keep_recent_user_turns.max(1);
    let (start, old) = replay_start(events)?;
    let Some(keep) = events[start..]
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, event)| matches!(event, DiaryEvent::UserInput { .. }))
        .nth(keep_turns - 1)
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
    let facts = super::repair_facts::RepairFacts::from_closed_events(&events[..keep]);
    card.current_instance.clone_from(&current_instance);
    card.active_clone = facts.focus(current_instance.as_deref());
    card.tried_and_failed = facts.failures()?;
    enum Diagnosis<'a> {
        Text(&'a str),
        Evidence(&'a Value),
    }
    let mut diagnosis = None;
    let mut plan = None;
    let mut names = BTreeMap::new();
    for event in &events[start..keep] {
        match event {
            DiaryEvent::UserInput { text, .. } => {
                names.clear();
                diagnosis = Some(Diagnosis::Text(text));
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
                status: ToolResultStatus::Ok,
                ..
            } => {
                let name = names.remove(&(turn_id.as_str(), call_id.as_str(), *call_index));
                if matches!(name, Some("crash.analyze" | "jar.inspect" | "mc.preflight")) {
                    diagnosis = Some(Diagnosis::Evidence(content));
                }
                if let Some(progress) = content.get("progress").and_then(Value::as_str) {
                    plan = Some(progress);
                }
            }
            DiaryEvent::AssistantText { text, .. } => {
                names.clear();
                if !text.is_empty() {
                    diagnosis = Some(Diagnosis::Text(text));
                }
            }
            _ => {}
        }
    }
    if let Some(latest) = diagnosis {
        card.core_problem_and_inspection = match latest {
            Diagnosis::Text(text) => clip(text),
            Diagnosis::Evidence(value) => clip(&value.to_string()),
        };
    }
    if let Some(plan) = plan {
        card.next_plan = clip(plan);
    }
    build_compaction_plan(events, card, keep_turns)
}

fn clip(text: &str) -> String {
    text.chars().take(600).collect()
}
