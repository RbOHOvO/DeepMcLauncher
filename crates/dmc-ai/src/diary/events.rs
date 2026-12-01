//! 会话 JSONL 的持久化事件与字段；稳定的标签和可缺省字段保证新旧日记可回放。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::plugins::McpToolSnapshot;
use crate::{compaction::WorkingMemoryCard, llm::UsageStats, undo::TurnSnapshotRefRecord};

/// 会话所属的存储作用域。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionScope {
    /// 全局会话。
    Global,
    /// 指定正式实例的会话。
    Instance {
        /// 实例 ID。
        instance_id: String,
    },
}

/// 历史分叉的来源节点，序号从零起算。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkOrigin {
    /// 原会话 ID。
    pub session_id: String,
    /// 原会话中包含在分叉内的最后一个事件序号。
    pub from_seq: u64,
}

/// 工具调用的真实结账状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ToolResultStatus {
    /// 已完成。
    Ok,
    /// 已执行且失败。
    Error,
    /// 异常中断，执行状态未知。
    Interrupted,
    /// 玩家拒绝审批。
    ApprovalDenied,
    /// 审批超时。
    ApprovalTimeout,
    /// 取消时尚未执行或安全中止。
    Cancelled,
}

/// 玩家确认卡的结账状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackDecision {
    /// 玩家批准。
    Approved,
    /// 玩家拒绝。
    Denied,
    /// 等待超时。
    Timeout,
    /// 用户取消。
    Cancelled,
    /// 软件重启后合成关闭。
    Interrupted,
}

/// 玩家消息附带的图片引用（二进制本体存放在会话产物目录，避免膨胀 JSONL）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImageAttachmentRef {
    /// 附件标识（`img_<ULID>`）。
    pub attachment_id: String,
    /// 图片 MIME 类型（`image/png` / `image/jpeg` / `image/webp` / `image/gif`）。
    pub mime_type: String,
    /// 展示文件名。
    pub file_name: String,
    /// 原始字节数。
    pub size_bytes: u64,
    /// 可选像素宽度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// 可选像素高度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// 一条只追加的会话日记。时间字段为 Unix 毫秒，行号是分叉与压缩共同使用的逻辑序号。
///
/// 封面冻结工具清单，上下文冻结第二层提示。每轮先追加玩家输入；模型随后可产生思考、
/// 正文或一批调用。派发前必须依原序写完并刷新整批 `ToolCall`，再进入审批与执行。
/// 结果按原序结账。若进程提前退出，恢复只追加中断决议和 `INTERRUPTED` 结果；
/// 因为无法断言崩溃前是否已有副作用，恢复过程绝不能重跑悬空调用。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DiaryEvent {
    /// 会话首行。
    SessionMeta {
        /// 会话 ID。
        session_id: String,
        /// 存储作用域。
        scope: SessionScope,
        /// 上游分叉位置。
        forked_from: Option<ForkOrigin>,
        /// 创建或分叉时公开给模型的 MCP 清单。旧日记缺省时仅沿用核心工具。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mcp_tools: Option<McpToolSnapshot>,
        /// 创建时间。
        created_at: i64,
    },
    /// 已脱敏的开聊快照，分叉和重启时沿用。
    SessionContext {
        /// 第二段提示的原始结构。
        snapshot: Value,
    },
    /// 已选定并绑定凭据的实际模型档案，供手动压缩沿用。
    TurnProfileSelected { turn_id: String, profile_id: String },
    /// Frozen player workflow, consumed only by an immediately following, matching user turn.
    TurnPresetApplied {
        turn_id: String,
        id: String,
        template_revision: u64,
        instruction: String,
    },
    /// 玩家开启一个对话轮次。
    UserInput {
        turn_id: String,
        text: String,
        attached_run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<crate::runtime::HarnessMode>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachmentRef>,
        created_at: i64,
    },
    /// 宿主为该轮启用了隔离副本排错保护。
    RepairModeEnabled {
        turn_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance_id: Option<String>,
        created_at: i64,
    },
    /// 模型思考过程。
    AssistantReasoning {
        /// 对话轮次 ID。
        turn_id: String,
        /// 思考正文。
        reasoning_content: String,
        /// 思考耗时（毫秒）。
        duration_ms: u64,
        /// 内容曾被脱敏。
        redacted: bool,
        /// 创建时间。
        created_at: i64,
    },
    /// 模型回复正文。
    AssistantText {
        /// 对话轮次 ID。
        turn_id: String,
        /// 回复正文。
        text: String,
        /// Provider finish reason. Historical diaries can omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finish_reason: Option<String>,
        /// 供应商返回的用量。
        usage: Option<UsageStats>,
        /// 创建时间。
        created_at: i64,
    },
    /// Optional provider aliases in emission order. Pairing on disk uses local journal IDs.
    ToolBatchIds { provider_ids: Vec<Option<String>> },
    /// A completed write and its cumulative undo receipt, persisted together before releasing its barrier.
    ToolCommitted {
        result: Box<DiaryEvent>,
        anchor: Option<TurnSnapshotRefRecord>,
    },
    /// 派发前已落盘的调用。
    ToolCall {
        /// 对话轮次 ID。
        turn_id: String,
        /// 供应商调用 ID。
        call_id: String,
        /// 原批次下标。
        call_index: usize,
        /// 点分工具名。
        tool_name: String,
        /// JSON 工具参数。
        arguments: Value,
        /// 创建时间。
        created_at: i64,
    },
    /// 调用结账结果。
    ToolResult {
        /// 对话轮次 ID。
        turn_id: String,
        /// 供应商调用 ID。
        call_id: String,
        /// 原批次下标。
        call_index: usize,
        /// 已结账状态。
        status: ToolResultStatus,
        /// 是否由工作台合成。
        synthetic: bool,
        /// 摘要或结构化结果。
        content: Value,
        /// 会话绑定的外置产物 ID。
        artifact_id: Option<String>,
        /// 创建时间。
        created_at: i64,
    },
    /// 已结束旧历史的工作记忆检查点。
    Compaction {
        /// 六项工作记忆。
        summary_card: WorkingMemoryCard,
        /// 归入摘要的最后一个逻辑事件序号（含）。
        compacted_through_seq: u64,
        /// 创建时间。
        created_at: i64,
    },
    /// 向玩家展示确认卡。
    FeedbackRequested {
        request_id: String,
        turn_id: String,
        card_kind: String,
        payload: Value,
        created_at: i64,
    },
    /// 确认卡的最终决定。
    FeedbackResolved {
        request_id: String,
        turn_id: String,
        decision: FeedbackDecision,
        selected_items: Option<Vec<String>>,
        created_at: i64,
    },
    /// 正式实例连续写入的撤回锚点。
    TurnSnapshotRef(TurnSnapshotRefRecord),
    /// 模型推理或轮次调度异常终止的脱敏错误记录（仅用于界面持久展示与排障，不参与模型历史回放）。
    TurnError {
        turn_id: String,
        code: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hint: Option<String>,
        created_at: i64,
    },
}
