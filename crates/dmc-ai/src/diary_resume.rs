//! 从闭合检查点恢复会话，按原序补齐中断事件并支持历史分叉。

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use dmc_core::security::Redactor;
use dmc_core::storage::{validate_id, FsPaths};
use dmc_core::{DmcError, DmcResult};
use serde_json::json;

use crate::diary::{
    now, session_path, DiaryEvent, FeedbackDecision, ForkOrigin, SessionDiary, ToolResultStatus,
    DISCARDED_TAIL,
};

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

/// 打开日记并为悬空卡片和调用补写中断结账，每条记录完成后立即刷新。
pub fn resume_session(path: &Path, redactor: &Redactor) -> DmcResult<ResumedSession> {
    let mut diary = SessionDiary::open(path, redactor, false)?;
    let (mut events, torn_tail) = read(diary.file())?;
    let compaction_index = events
        .iter()
        .rposition(|e| matches!(e, DiaryEvent::Compaction { .. }));
    let start = compaction_index.map_or(0, |index| index + 1);
    let interrupted = interruptions(&events[start..])?;
    diary.resume_at(events.len() as u64, torn_tail)?;
    if !interrupted.is_empty() {
        for event in interrupted {
            diary.append(&event)?;
        }
        // 回传磁盘原样，确保返回的合成事件也经过出口脱敏。
        events = read_session(path)?;
    }
    Ok(ResumedSession {
        diary,
        events,
        compaction_index,
    })
}

/// 复制历史至指定节点（含）并在同作用域创建独立日记。
pub fn fork_session(
    src_path: &Path,
    from_seq: u64,
    new_session_id: &str,
    paths: &FsPaths,
    redactor: &Redactor,
) -> DmcResult<SessionDiary> {
    validate_id(new_session_id)?;
    let events = read_session(src_path)?;
    let Some(DiaryEvent::SessionMeta {
        session_id, scope, ..
    }) = events.first()
    else {
        return Err(DmcError::invalid_params("会话封面缺失"));
    };
    let end = usize::try_from(from_seq)
        .ok()
        .filter(|index| *index < events.len())
        .ok_or_else(|| DmcError::invalid_params("分叉节点不存在"))?;
    let dest = session_path(paths, scope, new_session_id)?;
    let mut diary = SessionDiary::create_at(&dest, redactor)?;
    let copy = (|| {
        diary.append(&DiaryEvent::SessionMeta {
            session_id: new_session_id.to_owned(),
            scope: scope.clone(),
            forked_from: Some(ForkOrigin {
                session_id: session_id.clone(),
                from_seq,
            }),
            created_at: now(),
        })?;
        for event in &events[1..=end] {
            diary.append(event)?;
        }
        Ok(())
    })();
    if let Err(error) = copy {
        drop(diary);
        let _ = fs::remove_file(dest);
        return Err(error);
    }
    Ok(diary)
}

fn read(input: impl Read) -> DmcResult<(Vec<DiaryEvent>, bool)> {
    let mut reader = BufReader::new(input);
    let mut bytes = Vec::new();
    let mut events = Vec::new();
    let torn_tail = loop {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break false;
        }
        if !bytes.ends_with(b"\n") {
            break true;
        }
        if !bytes.ends_with(DISCARDED_TAIL) {
            let event = serde_json::from_slice(&bytes)
                .map_err(|_| DmcError::invalid_params("已提交的会话日记行损坏"))?;
            if matches!(event, DiaryEvent::SessionMeta { .. }) != events.is_empty() {
                return Err(DmcError::invalid_params("异常的会话封面位置"));
            }
            events.push(event);
        }
    };
    if events.is_empty() {
        return Err(DmcError::invalid_params("会话封面缺失"));
    }
    Ok((events, torn_tail))
}

fn interruptions(events: &[DiaryEvent]) -> DmcResult<Vec<DiaryEvent>> {
    let mut calls = BTreeMap::new();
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
            DiaryEvent::ToolResult {
                turn_id,
                call_id,
                call_index,
                ..
            } => {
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
        results.into_iter().map(
            |((turn_id, call_id), (_, call_index))| DiaryEvent::ToolResult {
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
            },
        ),
    );
    Ok(interrupted)
}
