//! 从闭合历史提取进度及六项工作记忆，保留四个最近玩家轮次。

use std::collections::BTreeMap;

use dmc_core::{AppCore, DmcResult};
use serde_json::Value;

use crate::compaction::{
    build_compaction_plan, replay_start, should_compact, WorkingMemoryCard, KEEP_RECENT_USER_TURNS,
};
use crate::diary::{DiaryEvent, SessionScope, ToolResultStatus};

/// 查找最近结账的目标进度。
pub(super) fn goal_progress(events: &[DiaryEvent]) -> Option<String> {
    let mut results = BTreeMap::new();
    for event in events.iter().rev() {
        match event {
            DiaryEvent::ToolResult {
                call_id,
                content,
                status: ToolResultStatus::Ok,
                ..
            } if content.get("goal").is_some() && content.get("progress").is_some() => {
                results.insert(call_id, content);
            }
            DiaryEvent::ToolCall {
                call_id, tool_name, ..
            } if tool_name == "goal.update" => {
                if let Some(value) = results.get(call_id) {
                    return Some(value.to_string());
                }
            }
            _ => {}
        }
    }
    None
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
            DiaryEvent::UserInput { text, .. } => card.core_problem_and_inspection = clip(text),
            DiaryEvent::ToolCall {
                call_id, tool_name, ..
            } => {
                names.insert(call_id, tool_name);
            }
            DiaryEvent::ToolResult {
                call_id,
                content,
                status,
                ..
            } if *status != ToolResultStatus::Ok => {
                let name = names.get(call_id).map_or("工具", |name| name.as_str());
                card.tried_and_failed
                    .push(format!("{name}：{}", clip(&content.to_string())));
            }
            DiaryEvent::ToolResult {
                call_id, content, ..
            } => {
                if let Some(clone) = content.get("clone_id").and_then(Value::as_str) {
                    card.active_clone = Some(clone.to_owned());
                }
                if names.get(call_id).is_some_and(|name| {
                    matches!(
                        name.as_str(),
                        "instance.apply_clone" | "instance.discard_clone"
                    )
                }) {
                    card.active_clone = None;
                }
                if let Some(progress) = content.get("progress").and_then(Value::as_str) {
                    card.next_plan = clip(progress);
                }
            }
            DiaryEvent::AssistantText { text, .. } if !text.is_empty() => {
                card.core_problem_and_inspection = clip(text);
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
