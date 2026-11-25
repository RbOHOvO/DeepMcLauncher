//! 工具闭合边界、六项工作记忆压缩与任务轮数守卫。

use std::collections::{BTreeMap, BTreeSet};

use dmc_core::{DmcError, DmcResult};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::diary::{now, DiaryEvent};
use crate::tools::canonical_json;

/// 每张压缩检查点都包含的六项工作记忆。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkingMemoryCard {
    /// 当前正式实例 ID。
    #[serde(deserialize_with = "required_optional")]
    pub current_instance: Option<String>,
    /// 当前隔离副本 ID。
    #[serde(deserialize_with = "required_optional")]
    pub active_clone: Option<String>,
    /// 当前活跃进程的运行 ID。
    pub active_runs: Vec<String>,
    /// 核心问题与最新体检结论。
    pub core_problem_and_inspection: String,
    /// 已尝试且失败的方案。
    pub tried_and_failed: Vec<String>,
    /// 接下来要做的事。
    pub next_plan: String,
}

fn required_optional<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}

/// 默认完整保留的最近玩家轮次数。
pub const KEEP_RECENT_USER_TURNS: usize = 4;

/// 检查工具批次已全部按一对一、同轮同下标结账。
pub fn is_closed_tool_boundary(events: &[DiaryEvent]) -> bool {
    let mut open = BTreeMap::new();
    let mut indexes = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut settling = false;
    for event in events {
        match event {
            DiaryEvent::ToolCall {
                turn_id,
                call_id,
                call_index,
                ..
            } => {
                if settling
                    || open.keys().next().is_some_and(|(turn, _)| *turn != turn_id)
                    || !seen.insert((turn_id, call_id))
                    || !indexes.insert((turn_id, *call_index))
                    || open.insert((turn_id, call_id), call_index).is_some()
                {
                    return false;
                }
            }
            DiaryEvent::ToolResult {
                turn_id,
                call_id,
                call_index,
                ..
            } => {
                if open.remove(&(turn_id, call_id)) != Some(call_index) {
                    return false;
                }
                settling = !open.is_empty();
                if !settling {
                    indexes.clear();
                    seen.clear();
                }
            }
            DiaryEvent::AssistantText { .. }
            | DiaryEvent::AssistantReasoning { .. }
            | DiaryEvent::UserInput { .. }
            | DiaryEvent::Compaction { .. }
                if !open.is_empty() =>
            {
                return false;
            }
            _ => {}
        }
    }
    open.is_empty()
}

/// 已达到 78% 的上下文高水位。生成压缩计划时另行校验工具边界。
pub fn should_compact(estimated_tokens: usize, context_window: usize) -> bool {
    context_window != 0 && (estimated_tokens as u128) * 100 >= (context_window as u128) * 78
}

/// 生成可追加检查点，按玩家轮次保留近期原文。
///
/// 若已没有更早的历史可压缩，返回空计划。传入完整日记以保留逻辑序号。
pub fn build_compaction_plan(
    events: &[DiaryEvent],
    summary_card: WorkingMemoryCard,
    keep_recent_user_turns: usize,
) -> DmcResult<Option<DiaryEvent>> {
    if keep_recent_user_turns == 0 {
        return Err(DmcError::invalid_params("必须保留至少一个完整的玩家轮次"));
    }
    let start = replay_start(events)?.0;
    if !is_closed_tool_boundary(&events[start..]) {
        return Err(DmcError::invalid_params(
            "存在未闭合的工具批次，暂时不能压缩",
        ));
    }
    let mut pending_cards = BTreeSet::new();
    for event in &events[start..] {
        match event {
            DiaryEvent::FeedbackRequested {
                turn_id,
                request_id,
                ..
            } => {
                pending_cards.insert((turn_id, request_id));
            }
            DiaryEvent::FeedbackResolved {
                turn_id,
                request_id,
                ..
            } => {
                pending_cards.remove(&(turn_id, request_id));
            }
            _ => {}
        }
    }
    if !pending_cards.is_empty() {
        return Err(DmcError::invalid_params("存在未结账的确认卡，暂时不能压缩"));
    }
    let mut turns = events[start..]
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(index, event)| {
            matches!(event, DiaryEvent::UserInput { .. }).then_some(start + index)
        });
    let Some(first_kept) = turns.nth(keep_recent_user_turns - 1) else {
        return Ok(None);
    };
    if turns.next().is_none() {
        return Ok(None);
    }
    Ok(Some(DiaryEvent::Compaction {
        summary_card,
        compacted_through_seq: (first_kept - 1) as u64,
        created_at: now(),
    }))
}

// 检查点位于尾部，保留区间可跨过检查点本身。
/// 从最近的压缩检查点确定提示回放范围。
pub(crate) fn replay_start(
    events: &[DiaryEvent],
) -> DmcResult<(usize, Option<&WorkingMemoryCard>)> {
    let last = events.iter().enumerate().rev().find_map(|(index, event)| {
        if let DiaryEvent::Compaction {
            summary_card,
            compacted_through_seq,
            ..
        } = event
        {
            Some((index, *compacted_through_seq, summary_card))
        } else {
            None
        }
    });
    match last {
        None => Ok((0, None)),
        Some((index, through, card)) => {
            let Some(start) = usize::try_from(through).ok().and_then(|n| n.checked_add(1)) else {
                return Err(DmcError::invalid_params("压缩检查点序号溢出"));
            };
            if start >= index || !matches!(events[start], DiaryEvent::UserInput { .. }) {
                return Err(DmcError::invalid_params("压缩检查点不在完整玩家轮次边界"));
            }
            Ok((start, Some(card)))
        }
    }
}

/// 停止分派下一轮工具的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopStopReason {
    /// 达到本任务获准的工具轮数。
    SoftTurnLimit,
    /// 连续四轮相同工具、参数和错误。
    NoProgressEarlyStop,
}

/// 一次工具失败，用来比较跨轮进展。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolFailure {
    tool_name: String,
    canonical_args_sha256: String,
    error_code: String,
}

impl ToolFailure {
    /// 根据规范化参数和错误码生成用于对比的失败记录。
    pub fn new(tool_name: &str, arguments: Value, error_code: &str) -> DmcResult<Self> {
        let bytes = serde_json::to_vec(&canonical_json(arguments))?;
        Ok(Self {
            tool_name: tool_name.to_owned(),
            canonical_args_sha256: hex::encode(Sha256::digest(bytes)),
            error_code: error_code.to_owned(),
        })
    }
}

/// 每个任务独立的工具轮数与无进展保护。
#[derive(Clone, Debug)]
pub struct LoopGuard {
    soft_turn_limit: usize,
    turns_used: usize,
    last_failure: Option<ToolFailure>,
    consecutive_failures: usize,
}

impl Default for LoopGuard {
    fn default() -> Self {
        Self::new(60)
    }
}

impl LoopGuard {
    /// 采用自定义软轮数上限创建任务守卫。
    pub fn new(soft_turn_limit: usize) -> Self {
        Self {
            soft_turn_limit,
            turns_used: 0,
            last_failure: None,
            consecutive_failures: 0,
        }
    }

    /// 记录已经结账的一整轮，传入本轮可用于判定无进展的失败。
    pub fn record_tool_turn(&mut self, failure: Option<ToolFailure>) -> Option<LoopStopReason> {
        self.turns_used = self.turns_used.saturating_add(1);
        self.consecutive_failures = match &failure {
            None => 0,
            Some(_) if failure == self.last_failure => self.consecutive_failures.saturating_add(1),
            Some(_) => 1,
        };
        self.last_failure = failure;
        self.stop_reason()
    }

    /// 在分派前查看是否已暂停。
    pub fn stop_reason(&self) -> Option<LoopStopReason> {
        if self.consecutive_failures >= 4 {
            Some(LoopStopReason::NoProgressEarlyStop)
        } else if self.turns_used >= self.soft_turn_limit {
            Some(LoopStopReason::SoftTurnLimit)
        } else {
            None
        }
    }

    /// 玩家明确批准后，增加任务剩余工具轮数并开启新的进展观察段。
    pub fn grant_extra_turns(&mut self, turns: usize) {
        if turns > 0 {
            self.soft_turn_limit = self.soft_turn_limit.saturating_add(turns);
            self.last_failure = None;
            self.consecutive_failures = 0;
        }
    }
}
