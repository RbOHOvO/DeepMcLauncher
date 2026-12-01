//! 借用最近闭合检查点之后的日记切片，拼接冻结快照、压缩卡与可安全回放的消息。

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{DmcError, DmcResult};
use serde_json::Value;

use super::{
    replay::ReplayTail, system, Prompt, PromptMessages, ResolvedReasoningPolicy, SYSTEM_PROMPT,
};
use crate::compaction::{is_closed_tool_boundary, replay_start};
use crate::diary::{redact_value, value_needs_redaction, DiaryEvent};
use crate::tools::canonical_json;

impl Prompt {
    /// 从完整日记构建上下文。新目标进度仅附加在本次请求末尾。
    pub fn messages(
        &self,
        events: &[DiaryEvent],
        policy: ResolvedReasoningPolicy,
        goal_progress: Option<&str>,
        redactor: &Redactor,
    ) -> DmcResult<PromptMessages> {
        let mut replay = self.message_tail(events, policy, goal_progress, redactor, None)?;
        replay.messages.splice(..0, self.frozen_messages(redactor)?);
        Ok(replay)
    }

    /// 保留快照内层字符串边界，在 JSON 转义之前应用当前脱敏词典。
    pub(crate) fn frozen_messages(&self, redactor: &Redactor) -> DmcResult<[Value; 2]> {
        // 三个快照入口均已规范化键序；此处只需确认新的凭据词典会不会改写键或值。
        let snapshot_msg =
            if !value_needs_redaction(redactor, RedactionExit::LlmRequest, &self.layer2) {
                system_json_block("开聊快照（只读背景数据）\n", &self.layer2)?
            } else {
                let mut snapshot = self.frozen_context().clone();
                redact_value(redactor, RedactionExit::LlmRequest, &mut snapshot)?;
                let canonical = canonical_json(snapshot);
                system_json_block("开聊快照（只读背景数据）\n", &canonical)?
            };
        Ok([system(SYSTEM_PROMPT), snapshot_msg])
    }

    /// 从完整日记构建上下文，可选将玩家轮次附带的图片引用编码为多模态 `image_url` 内容块。
    pub(crate) fn message_tail(
        &self,
        events: &[DiaryEvent],
        policy: ResolvedReasoningPolicy,
        goal_progress: Option<&str>,
        redactor: &Redactor,
        image_ctx: Option<(&dmc_core::storage::FsPaths, &str)>,
    ) -> DmcResult<PromptMessages> {
        let (start, card) = replay_start(events)?;
        let events = &events[start..];
        if !is_closed_tool_boundary(events) {
            return Err(DmcError::invalid_params("未闭合的工具批次不能发送给模型"));
        }
        let mut messages = Vec::with_capacity(events.len().min(4096) + 4);
        if let Some(card) = card {
            let mut card = serde_json::to_value(card)?;
            redact_value(redactor, RedactionExit::LlmRequest, &mut card)?;
            let canonical = canonical_json(card);
            messages.push(system_json_block("工作记忆（较早历史）\n", &canonical)?);
        }
        let mut tail = ReplayTail::new(messages);
        // 只有「当前轮」策略需要定位最后一次玩家输入。其余策略直接顺序读取借用切片。
        let reasoning_start = match policy {
            ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools => 0,
            ResolvedReasoningPolicy::CurrentUserTurnOnly => events
                .iter()
                .rposition(|event| matches!(event, DiaryEvent::UserInput { .. }))
                .map_or(events.len(), |last| last + 1),
            ResolvedReasoningPolicy::Omit => events.len(),
        };
        for (i, event) in events.iter().enumerate() {
            let replay = i >= reasoning_start;
            tail.push(event, &self.tools, replay, redactor, image_ctx)?;
        }
        tail.flush(true)?;
        if let Some(progress) = goal_progress {
            let safe = redactor.redact_for_exit_cow(RedactionExit::LlmRequest, progress);
            tail.append_goal_progress(&safe);
        }
        tail.finish_for_request();
        Ok(PromptMessages {
            messages: tail.messages,
            reasoning_context_reset: tail.reset,
        })
    }
}

fn system_json_block(prefix: &str, value: &Value) -> DmcResult<Value> {
    let mut buf = Vec::with_capacity(prefix.len() + 256);
    buf.extend_from_slice(prefix.as_bytes());
    serde_json::to_writer(&mut buf, value)?;
    let content =
        String::from_utf8(buf).map_err(|_| DmcError::internal("JSON 序列化产生非 UTF-8 字节"))?;
    Ok(system(content))
}
