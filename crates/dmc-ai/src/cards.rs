//! 工作台交互卡片、勾选即时评估与进程内反馈协议。

mod trial_observation;
pub use trial_observation::TrialObservationCard;

use async_trait::async_trait;
use dmc_core::mc::clones::{evaluate_partial_selection, CloneDiffReport, SelectionEvaluation};
use dmc_core::DmcResult;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::diary::FeedbackDecision;

/// 桌面端用于选择卡片组件的类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiCardKind {
    /// L2 操作确认。
    Approval,
    /// 整合包蓝图确认。
    Blueprint,
    /// 副本变更对比与勾选。
    CloneDiff,
    /// 轮数熔断或无进展早停。
    CircuitBreaker,
    /// 玩家核实二分试跑的复现结果。
    TrialObservation,
}

/// L2 操作的确认内容。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalCard {
    /// 等待确认的工具。
    pub tool_name: String,
    /// 已脱敏的目标摘要。
    pub target_summary: String,
    /// 需要确认的实际影响。
    pub risk_summary: String,
}

/// 待确认的整合包实施蓝图。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlueprintCard {
    /// 蓝图标题。
    pub title: String,
    /// 计划使用的 Minecraft 版本。
    pub mc_version: String,
    /// 计划使用的加载器。
    pub loader: String,
    /// 按实施顺序编排的计划。
    pub steps: Vec<String>,
}

/// 副本变更卡与当前勾选范围的验证结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloneDiffCard {
    /// 用于展示变更和冲突的三方报告。
    pub report: CloneDiffReport,
    /// 勾选范围以及需要展示的黄色警示。
    pub selection: SelectionEvaluation,
}

impl CloneDiffCard {
    /// 创建默认全选的对比卡。
    pub fn new(report: CloneDiffReport) -> Self {
        let selection = evaluate_partial_selection(&report, None);
        Self { report, selection }
    }

    /// 即时计算勾选后的状态。少选任意项即降级并显示未经试跑警示。
    pub fn evaluate_selection(&self, selected_paths: Option<&[String]>) -> SelectionEvaluation {
        evaluate_partial_selection(&self.report, selected_paths)
    }
}

/// 任务暂停的说明和可授予的额外工具轮数。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CircuitBreakerCard {
    /// 展示给玩家的暂停说明。
    pub message: String,
    /// 可继续的额外轮数，早停时为空。
    pub extra_turns: Option<usize>,
}

/// 回调收到的强类型卡片载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "card", rename_all = "snake_case")]
pub enum AiCard {
    /// L2 确认卡。
    Approval(ApprovalCard),
    /// 整合包蓝图。
    Blueprint(BlueprintCard),
    /// 副本变更勾选卡。
    CloneDiff(CloneDiffCard),
    /// 任务暂停卡。
    CircuitBreaker(CircuitBreakerCard),
    /// 玩家核实二分试跑的复现结果。
    TrialObservation(TrialObservationCard),
}

impl AiCard {
    /// 获取对应的桌面组件类别。
    pub fn kind(&self) -> AiCardKind {
        match self {
            Self::Approval(_) => AiCardKind::Approval,
            Self::Blueprint(_) => AiCardKind::Blueprint,
            Self::CloneDiff(_) => AiCardKind::CloneDiff,
            Self::CircuitBreaker(_) => AiCardKind::CircuitBreaker,
            Self::TrialObservation(_) => AiCardKind::TrialObservation,
        }
    }
}

/// 一张只对当前会话和轮次有效的反馈请求。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeedbackRequest {
    /// 工作台生成的请求 ID。
    pub request_id: String,
    /// 当前会话 ID。
    pub session_id: String,
    /// 当前对话轮次 ID。
    pub turn_id: String,
    /// 需要展示的卡片。
    pub card: AiCard,
}

/// 玩家对本次卡片的决议。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackReply {
    /// 本次请求的结账决定。
    pub decision: FeedbackDecision,
    /// 副本卡实际勾选的路径。
    pub selected_items: Option<Vec<String>>,
}

impl FeedbackReply {
    /// 构造只有决定、没有勾选项的回复。
    pub fn new(decision: FeedbackDecision) -> Self {
        Self {
            decision,
            selected_items: None,
        }
    }
}

/// 桌面宿主提供的异步人机反馈通道。
#[async_trait]
pub trait FeedbackChannel: Send + Sync {
    /// Whether a player is available to answer a trial observation request.
    fn supports_trial_observations(&self) -> bool {
        false
    }

    /// 展示卡片并等待本次反馈，取消令牌用于关闭等待中的卡片。
    async fn request_feedback(
        &self,
        req: FeedbackRequest,
        cancel: CancellationToken,
    ) -> DmcResult<FeedbackReply>;
}

/// 无界面时拒绝需要人工确认的操作。
#[derive(Clone, Copy, Debug, Default)]
pub struct AutoDenyFeedbackChannel;

#[async_trait]
impl FeedbackChannel for AutoDenyFeedbackChannel {
    async fn request_feedback(
        &self,
        _req: FeedbackRequest,
        cancel: CancellationToken,
    ) -> DmcResult<FeedbackReply> {
        Ok(FeedbackReply::new(if cancel.is_cancelled() {
            FeedbackDecision::Cancelled
        } else {
            FeedbackDecision::Denied
        }))
    }
}
