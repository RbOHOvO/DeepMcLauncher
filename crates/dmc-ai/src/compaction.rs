//! 工具闭合边界、六项工作记忆压缩与任务轮数守卫。

mod loop_guard;
mod settlement;

pub use loop_guard::{LoopGuard, LoopStopReason, ToolFailure};
pub use settlement::is_closed_tool_boundary;
pub(crate) use settlement::visit_settled;

use std::collections::BTreeSet;

use dmc_core::{DmcError, DmcResult};
use serde::{Deserialize, Deserializer, Serialize};

use crate::diary::{now, DiaryEvent};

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
    if has_pending_feedback(&events[start..]) {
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
    let first_kept = preset_start(events, first_kept);
    Ok(Some(DiaryEvent::Compaction {
        summary_card,
        compacted_through_seq: (first_kept - 1) as u64,
        created_at: now(),
    }))
}

fn has_pending_feedback(events: &[DiaryEvent]) -> bool {
    let mut pending_cards = BTreeSet::new();
    for event in events {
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
    !pending_cards.is_empty()
}

/// Keep a persisted activation attached to its user turn across checkpoint cuts.
fn preset_start(events: &[DiaryEvent], user: usize) -> usize {
    match (
        user.checked_sub(1).and_then(|i| events.get(i)),
        &events[user],
    ) {
        (
            Some(DiaryEvent::TurnPresetApplied { turn_id: a, .. }),
            DiaryEvent::UserInput { turn_id: b, .. },
        ) if a == b => user - 1,
        _ => user,
    }
}

/// 从最近检查点定位回放起点。保留区间可跨过尾部的检查点记录本身。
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
    let Some((index, through, card)) = last else {
        return Ok((0, None));
    };
    let Some(start) = usize::try_from(through).ok().and_then(|n| n.checked_add(1)) else {
        return Err(DmcError::invalid_params("压缩检查点序号溢出"));
    };
    let user = if matches!(
        events.get(start),
        Some(DiaryEvent::TurnPresetApplied { .. })
    ) {
        start.saturating_add(1)
    } else {
        start
    };
    if user >= index
        || !matches!(events[user], DiaryEvent::UserInput { .. })
        || (start != user && preset_start(events, user) != start)
    {
        return Err(DmcError::invalid_params("压缩检查点不在完整玩家轮次边界"));
    }
    Ok((start, Some(card)))
}
