//! AI 流式消息、步骤用量、工具结账与撤回状态的统一事件载荷。

use std::borrow::Cow;

use dmc_core::security::RedactionExit;
use dmc_core::{AppCore, TOPIC_AI_STREAM_DELTA};
use serde::{Deserialize, Serialize};

use crate::diary::ToolResultStatus;
use crate::llm::UsageStats;
use crate::undo::TurnSnapshotRefRecord;

/// 发布到 `ai.stream_delta` 的统一载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiStreamDeltaEvent {
    /// 当前会话。
    pub session_id: String,
    /// 当前玩家轮次。
    pub turn_id: String,
    /// 事件类型与其专属字段。
    #[serde(flatten)]
    pub delta: AiStreamDelta,
}

/// AI 流式事件的判别类型。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AiStreamDelta {
    /// 已脱敏的正文。
    Text {
        /// 正文增量。
        delta: String,
    },
    /// 已脱敏的思考内容。
    Reasoning {
        /// 思考增量。
        delta: String,
    },
    /// 模型单步返回的用量。
    Usage {
        /// 供应商报告的用量，字段直接位于事件上。
        #[serde(flatten)]
        usage: UsageStats,
    },
    /// 已登记、将由调度器处理的工具调用。
    ToolCall {
        /// 供应商调用 ID。
        call_id: String,
        /// 调用在本批次中的下标。
        call_index: usize,
        /// 启动器工具命令。
        tool_name: String,
    },
    /// 已结账的工具调用。
    ToolResult {
        /// 已校验并脱敏的工具命令。
        #[serde(default)]
        tool_name: String,
        /// 供应商调用 ID。
        call_id: String,
        /// 调用在本批次中的下标。
        call_index: usize,
        /// 实际结账状态。
        status: ToolResultStatus,
        /// 已外置的结果引用。
        artifact_id: Option<String>,
    },
    /// 本轮正式实例撤回锚点及当前可用状态。
    TurnSnapshotRef {
        /// 已持久化的连续段锚点。
        turn_snapshot_ref: TurnSnapshotRefRecord,
        /// 当前是否可快捷撤回。
        can_undo: bool,
    },
}

impl AiStreamDeltaEvent {
    /// 将增量关联到可信的会话和玩家轮次。
    pub(crate) fn new(session_id: &str, turn_id: &str, delta: AiStreamDelta) -> Self {
        Self {
            session_id: session_id.to_owned(),
            turn_id: turn_id.to_owned(),
            delta,
        }
    }

    /// 通过工具出口脱敏后广播结构化事件。
    pub(crate) fn publish(mut self, core: &AppCore) {
        if core.events().receiver_count() == 0 {
            return;
        }
        let text = match &mut self.delta {
            AiStreamDelta::Text { delta } | AiStreamDelta::Reasoning { delta } => Some(delta),
            AiStreamDelta::ToolCall { tool_name, .. }
            | AiStreamDelta::ToolResult { tool_name, .. } => Some(tool_name),
            _ => None,
        };
        if let Some(text) = text {
            if let Cow::Owned(masked) = core
                .redactor()
                .redact_for_exit_cow(RedactionExit::ToolResult, text)
            {
                *text = masked;
            }
        }
        core.events().publish_typed(TOPIC_AI_STREAM_DELTA, &self);
    }
}

impl crate::AiWorkbench {
    /// 将撤回后的权威状态推送到统一事件频道。
    pub(crate) fn publish_undo_anchor(
        &self,
        session: &str,
        anchor: &TurnSnapshotRefRecord,
        can_undo: bool,
    ) {
        publish_undo_anchor(self.core(), session, anchor, can_undo);
    }
}

/// 推送新写入或已更新的锚点。
pub(crate) fn publish_undo_anchor(
    core: &AppCore,
    session: &str,
    anchor: &TurnSnapshotRefRecord,
    can_undo: bool,
) {
    if core.events().receiver_count() == 0 {
        return;
    }
    let redactor = core.redactor();
    let mut safe_anchor = anchor.clone();
    // 路径来自玩家工作区，在构造事件前先清洗路径文本，移动指纹避免重复克隆。
    safe_anchor.target_fingerprints = std::mem::take(&mut safe_anchor.target_fingerprints)
        .into_iter()
        .map(|(path, fingerprint)| {
            let safe_path = match redactor.redact_for_exit_cow(RedactionExit::ToolResult, &path) {
                Cow::Borrowed(_) => path,
                Cow::Owned(masked) => masked,
            };
            (safe_path, fingerprint)
        })
        .collect();
    AiStreamDeltaEvent::new(
        session,
        &anchor.turn_id,
        AiStreamDelta::TurnSnapshotRef {
            turn_snapshot_ref: safe_anchor,
            can_undo,
        },
    )
    .publish(core);
}

#[cfg(test)]
#[path = "tests/stream_events.rs"]
mod tests;
