//! 管理只能由桌面宿主决议的审批及反馈卡片，并提供补查接口。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{
    DispatchChannel, DmcError, DmcResult, EventBus, L3ApprovalHandler, L3ApprovalRequest,
    L3Decision,
};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use crate::cards::{FeedbackChannel, FeedbackReply, FeedbackRequest};
use crate::diary::{redact_value, FeedbackDecision};

/// 桌面端 L3 60 秒红框审批弹窗请求事件频道。
pub const TOPIC_DESKTOP_L3_APPROVAL_REQUESTED: &str = "desktop.l3_approval_requested";

/// 桌面端 AI 交互卡片（L2 审批 / 蓝图 / 副本 Diff / 熔断）请求事件频道。
pub const TOPIC_AI_FEEDBACK_REQUESTED: &str = "ai.feedback_requested";

const MAX_L3_TIMEOUT_SECS: u64 = 60;

/// 发布至 `TOPIC_DESKTOP_L3_APPROVAL_REQUESTED` 的脱敏弹窗载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopL3ApprovalEvent {
    /// 本次服务端生成的唯一审批请求 ID。
    pub request_id: String,
    /// 触发审批的来源渠道（`desktop_ui` 或 `local_http_api`）。
    pub channel: String,
    /// 待审批的命令名。
    pub command: String,
    /// 已脱敏的目标路径或参数摘要。
    pub target_summary: String,
    /// 已脱敏的风险影响说明。
    pub risk_summary: String,
    /// 服务端强制倒计时秒数（最高 60 秒）。
    pub fixed_timeout_secs: u64,
}

fn channel_label(channel: DispatchChannel) -> &'static str {
    match channel {
        DispatchChannel::DesktopUi => "desktop_ui",
        DispatchChannel::LocalHttpApi => "local_http_api",
        DispatchChannel::OfflineCli => "offline_cli",
    }
}

struct PendingEntryGuard<'a, T> {
    map: &'a StdMutex<BTreeMap<String, T>>,
    id: String,
}

impl<T> Drop for PendingEntryGuard<'_, T> {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

struct PendingL3Entry {
    sender: oneshot::Sender<L3Decision>,
    deadline: Instant,
    event: DesktopL3ApprovalEvent,
}

/// 已脱敏的桌面 AI 卡片请求载荷。
pub type DesktopAiFeedbackEvent = FeedbackRequest;

struct PendingFeedbackEntry {
    sender: Option<oneshot::Sender<FeedbackReply>>,
    event: DesktopAiFeedbackEvent,
}

/// 进程内 L3 60 秒红框审批中心（供桌面 UI、AI 工作台与本机 HTTP 渠道共用弹窗，决议口仅限进程内调用）。
pub struct DesktopApprovalHub {
    events: EventBus,
    redactor: Arc<Redactor>,
    pending: StdMutex<BTreeMap<String, PendingL3Entry>>,
}

impl fmt::Debug for DesktopApprovalHub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopApprovalHub")
            .field("pending", &self.pending_count())
            .finish_non_exhaustive()
    }
}

impl DesktopApprovalHub {
    /// 绑定核心事件总线与共享脱敏器创建审批中心。
    pub fn new(events: EventBus, redactor: Arc<Redactor>) -> Self {
        Self {
            events,
            redactor,
            pending: StdMutex::new(BTreeMap::new()),
        }
    }

    /// 当前挂起等待真人类确认的 L3 请求数量。
    pub fn pending_count(&self) -> usize {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        pending
            .values()
            .filter(|entry| entry.deadline > now)
            .count()
    }

    /// 补查仍可响应的弹窗，返回更新后的剩余秒数。
    pub fn pending_l3_approvals(&self) -> Vec<DesktopL3ApprovalEvent> {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        pending
            .values()
            .filter(|entry| entry.deadline > now)
            .map(|entry| {
                let mut event = entry.event.clone();
                let remaining = entry.deadline - now;
                event.fixed_timeout_secs =
                    remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0);
                event
            })
            .collect()
    }

    /// 进程内提交 L3 决议，未挂起或已过期的请求返回 `Ok(false)`。
    pub fn resolve_l3_approval(&self, request_id: &str, decision: L3Decision) -> DmcResult<bool> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = pending.remove(request_id) else {
            return Ok(false);
        };
        if Instant::now() >= entry.deadline {
            let _ = entry.sender.send(L3Decision::Timeout);
            return Ok(false);
        }
        Ok(entry.sender.send(decision).is_ok())
    }
}

#[async_trait]
impl L3ApprovalHandler for DesktopApprovalHub {
    async fn request_approval(&self, req: L3ApprovalRequest) -> DmcResult<L3Decision> {
        let request_id = format!("l3_{}", Ulid::new());
        let timeout_secs = req.fixed_timeout_secs.clamp(1, MAX_L3_TIMEOUT_SECS);
        let (tx, mut rx) = oneshot::channel();
        let redact = |s: &str| self.redactor.redact_for_exit(RedactionExit::ToolResult, s);
        let event = DesktopL3ApprovalEvent {
            request_id,
            channel: channel_label(req.channel).to_owned(),
            command: redact(&req.command),
            target_summary: redact(&req.target_summary),
            risk_summary: redact(&req.risk_summary),
            fixed_timeout_secs: timeout_secs,
        };
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                event.request_id.clone(),
                PendingL3Entry {
                    sender: tx,
                    deadline,
                    event: event.clone(),
                },
            );
        let _cleanup = PendingEntryGuard {
            map: &self.pending,
            id: event.request_id.clone(),
        };
        self.events
            .publish_typed(TOPIC_DESKTOP_L3_APPROVAL_REQUESTED, &event);
        match tokio::time::timeout_at(deadline, &mut rx).await {
            Ok(Ok(decision)) => Ok(decision),
            Ok(Err(_)) => Ok(L3Decision::Timeout),
            Err(_) => {
                let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                match pending.remove(&event.request_id) {
                    Some(_) => Ok(L3Decision::Timeout),
                    None => Ok(rx.try_recv().unwrap_or(L3Decision::Timeout)),
                }
            }
        }
    }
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
        let sender = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(request_id)
            .and_then(|entry| entry.sender.take());
        let reply = FeedbackReply {
            decision,
            selected_items,
        };
        Ok(sender.is_some_and(|sender| sender.send(reply).is_ok()))
    }
}

#[async_trait]
impl FeedbackChannel for DesktopFeedbackHub {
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
        redact_value(&self.redactor, RedactionExit::ToolResult, &mut payload)?;
        let event: DesktopAiFeedbackEvent = serde_json::from_value(payload)?;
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

#[cfg(test)]
#[path = "../tests/approval.rs"]
mod tests;
