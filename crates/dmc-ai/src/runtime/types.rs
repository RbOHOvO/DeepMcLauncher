//! 工作台轮次请求、运行模式、结束状态与返回结果契约。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::diary::{FeedbackDecision, SessionScope};
use crate::llm::UsageStats;
use crate::prompt::{HostSummary, ReasoningEffort};
use crate::undo::TurnSnapshotRefRecord;

/// 对齐 DeepSeek Harness 的单轮权限与执行模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HarnessMode {
    /// 标准审批：只读工具自动执行，修改类 L2 工具弹卡片确认，L3 强制红框审批。
    #[default]
    Default,
    /// 规划只读（Plan Mode）：拦截一切修改类工具，仅允许只读调研与方案规划。
    Plan,
    /// 自动写入（Workspace Write）：沙盒内 L2 写操作自动批准；副本应用 Diff 与 L3 仍强制确认。
    AutoEdit,
}

/// 启动或继续一个会话轮次所需的可信输入。
#[derive(Clone, Debug)]
pub struct RunTurnRequest {
    /// 已分配的会话 ID。
    pub session_id: String,
    /// 全局或正式实例作用域。
    pub scope: SessionScope,
    /// 玩家输入。
    pub text: String,
    /// 可选随消息附带的截图或图片列表。
    pub images: Vec<crate::desktop_schema::AiImageInput>,
    /// 一键修复附带的可选运行 ID。
    pub attached_run_id: Option<String>,
    /// 当前轮使用的配置档 ID，省略时使用启用的主模型。
    pub profile_id: Option<String>,
    /// 宿主采集的开聊硬件快照，旧会话沿用初始记录。
    pub host_summary: Option<HostSummary>,
    /// 本轮权限与运行模式（默认标准审批）。
    pub mode: HarnessMode,
    /// 本轮推理深度档位（默认跟随模型，DeepSeek V4.1 Flash 支持 off/low/high/max）。
    pub effort: ReasoningEffort,
}

impl RunTurnRequest {
    /// 附上桌面宿主的排错选项，兼容现有 Rust 请求构造方式。
    pub(crate) fn with_repair_mode(self, repair_mode: bool) -> RepairAwareTurnRequest {
        RepairAwareTurnRequest {
            request: self,
            repair_mode,
            preset: None,
        }
    }
}

/// 工作台执行所需的轮次请求及其排错意图。
pub(crate) struct RepairAwareTurnRequest {
    pub request: RunTurnRequest,
    pub repair_mode: bool,
    pub preset: Option<crate::presets::StoredPreset>,
}

/// 玩家轮次的最终状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "decision", rename_all = "snake_case")]
pub enum RunTurnStatus {
    /// 模型正常给出最终答复。
    Completed,
    /// The provider stopped at its output length limit.
    Truncated,
    /// The provider filtered the answer.
    ContentFiltered,
    /// An unrecognized provider finish reason ended the text reply.
    Incomplete,
    /// 已按真实结账状态取消。
    Cancelled,
    /// 玩家拒绝审批或审批超时。
    StoppedByFeedback(FeedbackDecision),
    /// 达到获准的工具轮数，已请求总结。
    StoppedTurnLimit,
    /// 连续四轮无进展，已停止派发。
    StoppedNoProgress,
}

/// 一次玩家输入结束后的正文、用量与撤回锚点。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunTurnOutcome {
    /// 可查阅日记的玩家轮次 ID。
    pub turn_id: String,
    /// 本轮结束原因。
    pub status: RunTurnStatus,
    /// 最后一步的脱敏正文。
    pub text: String,
    /// 本轮模型响应报告的单步用量。
    pub usage: Vec<UsageStats>,
    /// 按正式实例归并的撤回锚点。
    pub turn_snapshot_refs: Vec<TurnSnapshotRefRecord>,
}
