//! 校验工具批次的配对与结账顺序，为压缩和增量修复记录提供同一条边界。

use std::collections::BTreeMap;

use crate::diary::DiaryEvent;

/// 检查工具批次已全部按一对一、同轮同下标结账。
pub fn is_closed_tool_boundary(events: &[DiaryEvent]) -> bool {
    visit_settled(events, |_, _| {}) == Some(events.len())
}

/// Visit only whole validated batches. An incomplete tail resumes at its first call.
/// Malformed settlements invalidate the entire projection, including earlier callbacks.
pub(crate) fn visit_settled(
    events: &[DiaryEvent],
    mut visit: impl FnMut(usize, &DiaryEvent),
) -> Option<usize> {
    let mut batch = PendingBatch::default();
    for (seq, event) in events.iter().enumerate() {
        match event {
            DiaryEvent::ToolCall {
                turn_id,
                call_id,
                call_index,
                ..
            } => {
                batch.register((turn_id, call_id, *call_index), seq);
            }
            DiaryEvent::ToolResult {
                turn_id,
                call_id,
                call_index,
                ..
            } => {
                batch.settle((turn_id, call_id, *call_index), event, &mut visit)?;
            }
            DiaryEvent::AssistantText { .. }
            | DiaryEvent::AssistantReasoning { .. }
            | DiaryEvent::UserInput { .. }
            | DiaryEvent::Compaction { .. }
                if !batch.open.is_empty() =>
            {
                batch.valid = false
            }
            _ => {}
        }
    }
    Some(if batch.open.is_empty() {
        events.len()
    } else {
        batch.start
    })
}

type CallKey<'a> = (&'a String, &'a String, usize);

#[derive(Default)]
struct PendingBatch<'a> {
    open: BTreeMap<CallKey<'a>, usize>,
    settled: Vec<(usize, &'a DiaryEvent)>,
    start: usize,
    valid: bool,
    last_result_index: Option<usize>,
}

impl<'a> PendingBatch<'a> {
    fn register(&mut self, key: CallKey<'a>, seq: usize) {
        if self.open.is_empty() {
            self.start = seq;
            self.valid = true;
            self.last_result_index = None;
        } else {
            // Until the first result, every call ID used by this batch is still in the map.
            let (turn, id, _) = key;
            self.valid &= self.last_result_index.is_none()
                && self
                    .open
                    .first_key_value()
                    .is_some_and(|(first, _)| first.0 == turn)
                && self
                    .open
                    .range((turn, id, 0)..=(turn, id, usize::MAX))
                    .next()
                    .is_none();
        }
        self.open.insert(key, seq);
    }

    fn settle(
        &mut self,
        key: CallKey<'a>,
        event: &'a DiaryEvent,
        visit: &mut impl FnMut(usize, &DiaryEvent),
    ) -> Option<()> {
        let origin = self.open.remove(&key)?;
        let (_, _, index) = key;
        self.valid &= self
            .last_result_index
            .is_none_or(|previous| previous < index);
        self.last_result_index = Some(index);
        if !self.open.is_empty() {
            self.settled.push((origin, event));
            return Some(());
        }
        if !self.valid {
            return None;
        }
        // The final result closes the batch. Single-call batches need no result buffer.
        for (origin, result) in self.settled.drain(..) {
            visit(origin, result);
        }
        visit(origin, event);
        Some(())
    }
}
