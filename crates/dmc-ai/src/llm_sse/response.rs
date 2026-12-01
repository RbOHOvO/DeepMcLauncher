//! 流式响应数据模型，区分实时正文增量、完整回复和待校验的工具调用。

use serde_json::Value;

use crate::llm::UsageStats;

/// 解析后的原始内容增量。经脱敏后才可对外发布。
#[derive(Debug, PartialEq, Eq)]
pub enum StreamDelta {
    /// 正文片段。
    Text(String),
    /// 思考片段。
    Reasoning(String),
}

/// 可供下一步校验的完整工具调用。
#[derive(Debug, PartialEq, Eq)]
pub struct StreamToolCall {
    /// 供应商提供的原批次下标。
    pub index: usize,
    /// 供应商调用 ID。
    pub id: String,
    /// OpenAI 编码后的工具名。
    pub name: String,
    /// 解析为 JSON 对象的参数。
    pub arguments: Value,
}

impl StreamResponse {
    pub(crate) fn incomplete_text(&self) -> Option<(crate::runtime::RunTurnStatus, &'static str)> {
        use crate::runtime::RunTurnStatus;
        if !self.tool_calls.is_empty() {
            return None;
        }
        match self.finish_reason.as_deref()? {
            "stop" | "end_turn" | "stop_sequence" => None,
            "length" | "max_tokens" => Some((
                RunTurnStatus::Truncated,
                "\n[回复已达到模型输出上限，内容未完。]",
            )),
            "content_filter" | "safety" => Some((
                RunTurnStatus::ContentFiltered,
                "\n[模型已过滤此回复，内容可能不完整。]",
            )),
            _ => Some((
                RunTurnStatus::Incomplete,
                "\n[模型提前结束回复，内容可能不完整。]",
            )),
        }
    }
}

/// 完整的单候选流式回复。工具参数在执行前仍需校验。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StreamResponse {
    /// 回复正文。
    pub text: String,
    /// 结构化或标签形式的思考。
    pub reasoning_content: String,
    /// 按原下标排列的工具调用。
    pub tool_calls: Vec<StreamToolCall>,
    /// 最后一帧提供的完整用量。
    pub usage: Option<UsageStats>,
    /// 供应商结束原因。
    pub finish_reason: Option<String>,
}
