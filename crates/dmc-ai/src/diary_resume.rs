//! 从闭合检查点恢复会话，按原序补齐中断事件并支持历史分叉。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use dmc_core::security::Redactor;
use dmc_core::{DmcError, DmcResult};
use serde_json::json;

use crate::diary::{now, DiaryEvent, FeedbackDecision, SessionDiary, ToolResultStatus};

/// 已恢复的日记写者、完整历史及最近检查点的位置。
#[derive(Debug)]
pub struct ResumedSession {
    /// 可继续追加的单写者日记。
    pub diary: SessionDiary,
    /// 包括本次合成结账的全部合法事件，下标即逻辑序号。
    pub events: Vec<DiaryEvent>,
    /// 最近检查点的事件下标。
    pub compaction_index: Option<usize>,
}

impl ResumedSession {
    /// 最近检查点之后的活跃事件，包括合成结账。
    pub fn active_events(&self) -> &[DiaryEvent] {
        &self.events[self.compaction_index.map_or(0, |index| index + 1)..]
    }
}

/// 读取合法 JSONL 记录。忽略末尾未提交的半行。
pub fn read_session(path: &Path) -> DmcResult<Vec<DiaryEvent>> {
    Ok(read(File::open(path)?)?.0)
}

/// 只读取不可变的首行，以核对既有会话封面。
pub(crate) fn read_session_meta(path: &Path) -> DmcResult<DiaryEvent> {
    let mut line = Vec::new();
    BufReader::new(File::open(path)?.take(crate::diary::MAX_COVER_BYTES as u64))
        .read_until(b'\n', &mut line)?;
    if !line.ends_with(b"\n") {
        return Err(DmcError::sandbox_violation("会话封面缺失或不完整"));
    }
    serde_json::from_slice(&line).map_err(|_| DmcError::sandbox_violation("会话封面格式无效"))
}

/// 打开日记并为悬空卡片和调用补写中断结账，每条记录完成后立即刷新。
pub fn resume_session(path: &Path, redactor: &Redactor) -> DmcResult<ResumedSession> {
    resume_session_checked(path, redactor, |_| Ok(()))
}

/// 持日记写者锁核对封面后再补写恢复事件。
pub(crate) fn resume_session_checked(
    path: &Path,
    redactor: &Redactor,
    check_meta: impl FnOnce(&DiaryEvent) -> DmcResult<()>,
) -> DmcResult<ResumedSession> {
    let mut diary = SessionDiary::open(path, redactor, false)?;
    let (mut events, torn_tail) = read(diary.file())?;
    check_meta(&events[0])?;
    let compaction_index = events
        .iter()
        .rposition(|e| matches!(e, DiaryEvent::Compaction { .. }));
    let start = compaction_index.map_or(0, |index| index + 1);
    let interrupted = interruptions(&events[start..])?;
    diary.resume_at(events.len() as u64, torn_tail)?;
    for event in interrupted {
        let (_, record) = diary.append_record(&event)?;
        events.push(serde_json::from_value(record)?);
    }
    diary.consume_through(diary.offsets().1);
    Ok(ResumedSession {
        diary,
        events,
        compaction_index,
    })
}

mod fork;
mod reader;
/// 按作用域与文件身份缓存桌面会话摘要。
pub(crate) mod summary;
/// 复制历史与所引用的产物，并原子发布分叉日记。
pub use fork::fork_session;
pub(crate) use fork::fork_session_with_tools;
pub(crate) use reader::read;
pub(crate) mod undo_status;

fn interruptions(events: &[DiaryEvent]) -> DmcResult<Vec<DiaryEvent>> {
    let mut calls = BTreeMap::new();
    let mut committed = BTreeMap::new();
    let mut pending_anchors = BTreeMap::new();
    let mut feedback = BTreeMap::new();
    for (seq, event) in events.iter().enumerate() {
        match event {
            DiaryEvent::ToolCall {
                turn_id,
                call_id,
                call_index,
                ..
            } => {
                if calls
                    .insert((turn_id, call_id), (seq, *call_index))
                    .is_some()
                {
                    return Err(DmcError::invalid_params("未结账的工具调用 ID 重复"));
                }
            }
            DiaryEvent::ToolCommitted { result, anchor } => {
                let DiaryEvent::ToolResult {
                    turn_id,
                    call_id,
                    call_index,
                    ..
                } = result.as_ref()
                else {
                    return Err(DmcError::invalid_params("工具提交凭据缺少结账结果"));
                };
                if !matches!(calls.get(&(turn_id, call_id)), Some((_, index)) if index == call_index)
                    || committed
                        .insert((turn_id, call_id), result.as_ref())
                        .is_some()
                {
                    return Err(DmcError::invalid_params("工具提交凭据与待结账调用不匹配"));
                }
                if let Some(anchor) = anchor {
                    if &anchor.turn_id != turn_id {
                        return Err(DmcError::invalid_params("工具提交凭据与撤回轮次不匹配"));
                    }
                    pending_anchors.insert((&anchor.turn_id, &anchor.instance_id), anchor);
                }
            }
            DiaryEvent::TurnSnapshotRef(anchor) => {
                pending_anchors.remove(&(&anchor.turn_id, &anchor.instance_id));
            }
            DiaryEvent::ToolResult {
                turn_id,
                call_id,
                call_index,
                ..
            } => {
                committed.remove(&(turn_id, call_id));
                if !matches!(calls.remove(&(turn_id, call_id)), Some((_, index)) if index == *call_index)
                {
                    return Err(DmcError::invalid_params("工具结果不匹配已登记的调用"));
                }
            }
            DiaryEvent::FeedbackRequested {
                request_id,
                turn_id,
                ..
            } => {
                if feedback.insert((turn_id, request_id), seq).is_some() {
                    return Err(DmcError::invalid_params("未结账的确认卡 ID 重复"));
                }
            }
            DiaryEvent::FeedbackResolved {
                request_id,
                turn_id,
                ..
            } if feedback.remove(&(turn_id, request_id)).is_none() => {
                return Err(DmcError::invalid_params("确认决定不匹配已登记的卡片"));
            }
            _ => {}
        }
    }
    let mut cards: Vec<_> = feedback.into_iter().collect();
    cards.sort_unstable_by_key(|(_, seq)| *seq);
    let mut results: Vec<_> = calls.into_iter().collect();
    let mut first_in_turn = BTreeMap::new();
    for ((turn_id, _), (seq, _)) in &results {
        let first = first_in_turn.entry(*turn_id).or_insert(*seq);
        *first = (*first).min(*seq);
    }
    results.sort_unstable_by_key(|((turn_id, _), (seq, index))| {
        (first_in_turn[turn_id], *index, *seq)
    });

    let mut interrupted = Vec::with_capacity(cards.len() + results.len());
    interrupted.extend(cards.into_iter().map(|((turn_id, request_id), _)| {
        DiaryEvent::FeedbackResolved {
            request_id: request_id.clone(),
            turn_id: turn_id.clone(),
            decision: FeedbackDecision::Interrupted,
            selected_items: None,
            created_at: now(),
        }
    }));
    interrupted.extend(
        results
            .into_iter()
            .map(|((turn_id, call_id), (_, call_index))| {
                if let Some(result) = committed.get(&(turn_id, call_id)) {
                    return (*result).clone();
                }
                DiaryEvent::ToolResult {
                    call_id: call_id.clone(),
                    turn_id: turn_id.clone(),
                    call_index,
                    status: ToolResultStatus::Interrupted,
                    synthetic: true,
                    content: json!({
                        "ok": false, "error": {
                            "code": "INTERRUPTED",
                            "message": "上次操作因软件异常退出而中断，当前状态未知（未自动重跑）。",
                            "hint": "请先调用只读查询工具核对当前实例与文件状态，再决定下一步。"
                        }
                    }),
                    artifact_id: None,
                    created_at: now(),
                }
            }),
    );
    interrupted.extend(
        pending_anchors
            .into_values()
            .cloned()
            .map(DiaryEvent::TurnSnapshotRef),
    );
    Ok(interrupted)
}
