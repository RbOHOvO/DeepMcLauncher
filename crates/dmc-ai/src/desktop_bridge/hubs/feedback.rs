//! 发布脱敏的 AI 反馈卡片，将单次玩家选择交还等待中的会话。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{DmcError, DmcResult, EventBus};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::PendingEntryGuard;
use crate::cards::{AiCard, FeedbackChannel, FeedbackReply, FeedbackRequest, TrialObservationCard};
use crate::diary::{redact_value_tracked, FeedbackDecision};

/// 桌面端 AI 交互卡片（L2 审批 / 蓝图 / 副本 Diff / 熔断）请求事件频道。
pub const TOPIC_AI_FEEDBACK_REQUESTED: &str = "ai.feedback_requested";

/// 已脱敏的桌面 AI 卡片请求载荷。
pub type DesktopAiFeedbackEvent = FeedbackRequest;

struct PendingFeedbackEntry {
    sender: Option<oneshot::Sender<FeedbackReply>>,
    event: DesktopAiFeedbackEvent,
}

/// 进程内 AI 交互卡片反馈中心（支持 L2 确认、蓝图、副本 Diff 勾选与熔断续跑卡片）。
pub struct DesktopFeedbackHub {
    events: EventBus,
    redactor: Arc<Redactor>,
    pending: StdMutex<BTreeMap<String, PendingFeedbackEntry>>,
}

impl fmt::Debug for DesktopFeedbackHub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopFeedbackHub")
            .field("pending", &self.pending_count())
            .finish_non_exhaustive()
    }
}

impl DesktopFeedbackHub {
    /// 绑定核心事件总线与共享脱敏器创建卡片反馈中心。
    pub fn new(events: EventBus, redactor: Arc<Redactor>) -> Self {
        Self {
            events,
            redactor,
            pending: StdMutex::new(BTreeMap::new()),
        }
    }

    /// 当前挂起等待玩家响应的 AI 卡片数量。
    pub fn pending_count(&self) -> usize {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|entry| entry.sender.is_some())
            .count()
    }

    /// 补查未决的 AI 交互卡片。
    pub fn pending_ai_feedbacks(&self) -> Vec<DesktopAiFeedbackEvent> {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|entry| entry.sender.is_some())
            .map(|entry| entry.event.clone())
            .collect()
    }

    /// 进程内专属 AI 卡片反馈入口（仅由桌面宿主 Tauri 命令调用，未挂起的 `request_id` 返回 `Ok(false)`）。
    pub fn resolve_ai_feedback(
        &self,
        request_id: &str,
        decision: FeedbackDecision,
        selected_items: Option<Vec<String>>,
    ) -> DmcResult<bool> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = pending
            .get_mut(request_id)
            .filter(|entry| entry.sender.is_some())
        else {
            return Ok(false);
        };
        if matches!(entry.event.card, AiCard::TrialObservation(_)) {
            if decision == FeedbackDecision::Approved {
                TrialObservationCard::selection(selected_items.as_deref())?;
            } else if selected_items
                .as_ref()
                .is_some_and(|items| !items.is_empty())
            {
                return Err(DmcError::invalid_params("取消试跑反馈时不能附带观测结果。"));
            }
        }
        let sender = entry.sender.take();
        let reply = FeedbackReply {
            decision,
            selected_items,
        };
        Ok(sender.is_some_and(|sender| sender.send(reply).is_ok()))
    }
}

#[async_trait]
impl FeedbackChannel for DesktopFeedbackHub {
    fn supports_trial_observations(&self) -> bool {
        true
    }

    async fn request_feedback(
        &self,
        req: FeedbackRequest,
        cancel: CancellationToken,
    ) -> DmcResult<FeedbackReply> {
        let (tx, rx) = oneshot::channel();
        if cancel.is_cancelled() {
            return Ok(FeedbackReply::new(FeedbackDecision::Cancelled));
        }
        let mut payload = serde_json::to_value(&req)?;
        let event =
            if redact_value_tracked(&self.redactor, RedactionExit::ToolResult, &mut payload)? {
                if matches!(req.card, AiCard::TrialObservation(_)) {
                    return Err(DmcError::conflict("试跑反馈的会话或试跑绑定无法安全展示。"));
                }
                serde_json::from_value(payload)?
            } else {
                req
            };
        let id = event.request_id.clone();
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.contains_key(&id) {
                return Err(DmcError::conflict("AI 卡片请求 ID 已在等待反馈"));
            }
            pending.insert(
                id.clone(),
                PendingFeedbackEntry {
                    sender: Some(tx),
                    event: event.clone(),
                },
            );
        }
        let _cleanup = PendingEntryGuard {
            map: &self.pending,
            id,
        };
        self.events
            .publish_typed(TOPIC_AI_FEEDBACK_REQUESTED, &event);
        tokio::select! {
            biased;
            () = cancel.cancelled() => Ok(FeedbackReply::new(FeedbackDecision::Cancelled)),
            res = rx => Ok(res.unwrap_or_else(|_| FeedbackReply::new(FeedbackDecision::Denied))),
        }
    }
}
