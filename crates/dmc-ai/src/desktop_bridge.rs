//! 桌面端 Tauri 进程内总控门面（`DesktopBridge`）与物理不可伪造审批中心（`INV-03`）。
//!
//! - `DesktopApprovalHub` 与 `DesktopFeedbackHub` 将 L3 60 秒红框确认及 AI 4 类交互卡片发布到 `EventBus`；
//! - `resolve_l3_approval` 与 `resolve_ai_feedback` **仅作为进程内 Rust 方法暴露给 Tauri 窗口命令**，
//!   绝不进入 `invoke_desktop`、`CommandDispatcher` 或本机 HTTP `/v1/call`，物理杜绝外部伪造审批。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{
    is_forbidden_http_command, AppCore, CallRequest, CommandDispatcher, DispatchChannel, DmcError,
    DmcResult, EventBus, L3ApprovalHandler, L3ApprovalRequest, L3Decision,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{oneshot, Mutex};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use crate::cards::{FeedbackChannel, FeedbackReply, FeedbackRequest};
use crate::diary::{redact_value, FeedbackDecision};
use crate::AiWorkbench;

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
    map: &'a StdMutex<BTreeMap<String, oneshot::Sender<T>>>,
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

/// 进程内 L3 60 秒红框审批中心（供桌面 UI、AI 工作台与本机 HTTP 渠道共用弹窗，决议口仅限进程内调用）。
pub struct DesktopApprovalHub {
    events: EventBus,
    redactor: Arc<Redactor>,
    pending: StdMutex<BTreeMap<String, oneshot::Sender<L3Decision>>>,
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
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// 进程内专属 L3 审批决议入口（仅由桌面宿主 Tauri 命令调用，未挂起的 `request_id` 返回 `Ok(false)`）。
    pub fn resolve_l3_approval(&self, request_id: &str, decision: L3Decision) -> DmcResult<bool> {
        let sender = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(request_id);
        Ok(sender.is_some_and(|tx| tx.send(decision).is_ok()))
    }
}

#[async_trait]
impl L3ApprovalHandler for DesktopApprovalHub {
    async fn request_approval(&self, req: L3ApprovalRequest) -> DmcResult<L3Decision> {
        let request_id = format!("l3_{}", Ulid::new());
        let timeout_secs = req.fixed_timeout_secs.clamp(1, MAX_L3_TIMEOUT_SECS);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id.clone(), tx);
        let _cleanup = PendingEntryGuard {
            map: &self.pending,
            id: request_id.clone(),
        };
        let redact = |s: &str| self.redactor.redact_for_exit(RedactionExit::ToolResult, s);
        let event = DesktopL3ApprovalEvent {
            request_id,
            channel: channel_label(req.channel).to_owned(),
            command: redact(&req.command),
            target_summary: redact(&req.target_summary),
            risk_summary: redact(&req.risk_summary),
            fixed_timeout_secs: timeout_secs,
        };
        self.events
            .publish_typed(TOPIC_DESKTOP_L3_APPROVAL_REQUESTED, &event);
        match tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await {
            Ok(Ok(decision)) => Ok(decision),
            Ok(Err(_)) | Err(_) => Ok(L3Decision::Timeout),
        }
    }
}

/// 进程内 AI 交互卡片反馈中心（支持 L2 确认、蓝图、副本 Diff 勾选与熔断续跑卡片）。
pub struct DesktopFeedbackHub {
    events: EventBus,
    redactor: Arc<Redactor>,
    pending: StdMutex<BTreeMap<String, oneshot::Sender<FeedbackReply>>>,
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
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).len()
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
            .remove(request_id);
        let reply = FeedbackReply {
            decision,
            selected_items,
        };
        Ok(sender.is_some_and(|tx| tx.send(reply).is_ok()))
    }
}

#[async_trait]
impl FeedbackChannel for DesktopFeedbackHub {
    async fn request_feedback(
        &self,
        req: FeedbackRequest,
        cancel: CancellationToken,
    ) -> DmcResult<FeedbackReply> {
        let id = req.request_id.clone();
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), tx);
        let _cleanup = PendingEntryGuard {
            map: &self.pending,
            id,
        };
        let mut payload = serde_json::to_value(&req)?;
        redact_value(&self.redactor, RedactionExit::ToolResult, &mut payload)?;
        self.events
            .publish_typed(TOPIC_AI_FEEDBACK_REQUESTED, &payload);
        tokio::select! {
            biased;
            () = cancel.cancelled() => Ok(FeedbackReply::new(FeedbackDecision::Cancelled)),
            res = rx => Ok(res.unwrap_or_else(|_| FeedbackReply::new(FeedbackDecision::Denied))),
        }
    }
}

/// 供 Tauri 桌面端直接持有的统一总控门面，收敛核心命令、`ai.*` 指令与不可伪造进程内审批。
#[derive(Clone)]
pub struct DesktopBridge {
    pub(crate) core: Arc<AppCore>,
    pub(crate) workbench: Arc<AiWorkbench>,
    pub(crate) desktop_dispatcher: Arc<CommandDispatcher>,
    pub(crate) approval_hub: Arc<DesktopApprovalHub>,
    pub(crate) feedback_hub: Arc<DesktopFeedbackHub>,
    pub(crate) active_turns: Arc<StdMutex<BTreeMap<String, CancellationToken>>>,
    pub(crate) profile_lock: Arc<Mutex<()>>,
}

impl fmt::Debug for DesktopBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopBridge")
            .field("active_sessions", &self.active_session_count())
            .field("pending_l3", &self.approval_hub.pending_count())
            .field("pending_feedback", &self.feedback_hub.pending_count())
            .finish_non_exhaustive()
    }
}

impl DesktopBridge {
    /// 基于共享 `AppCore` 装配桌面桥接门面，自动打通 L3 审批弹窗与 AI 卡片反馈通道。
    pub fn new(core: Arc<AppCore>) -> Self {
        let events = core.events().clone();
        let redactor = Arc::clone(core.redactor());
        let approval_hub = Arc::new(DesktopApprovalHub::new(
            events.clone(),
            Arc::clone(&redactor),
        ));
        let feedback_hub = Arc::new(DesktopFeedbackHub::new(events, redactor));
        let l3_trait: Arc<dyn L3ApprovalHandler> = Arc::clone(&approval_hub) as _;
        let fb_trait: Arc<dyn FeedbackChannel> = Arc::clone(&feedback_hub) as _;
        let workbench = Arc::new(
            AiWorkbench::new(Arc::clone(&core))
                .with_l3_approval_handler(Arc::clone(&l3_trait))
                .with_feedback_channel(fb_trait),
        );
        let desktop_dispatcher = Arc::new(
            CommandDispatcher::new((*core).clone(), DispatchChannel::DesktopUi)
                .with_l3_approval_handler(l3_trait),
        );
        Self {
            core,
            workbench,
            desktop_dispatcher,
            approval_hub,
            feedback_hub,
            active_turns: Arc::new(StdMutex::new(BTreeMap::new())),
            profile_lock: Arc::new(Mutex::new(())),
        }
    }

    /// 获取底层 `AppCore` 共享句柄。
    pub fn core(&self) -> &Arc<AppCore> {
        &self.core
    }

    /// 获取内置 `AiWorkbench` 共享句柄。
    pub fn workbench(&self) -> &Arc<AiWorkbench> {
        &self.workbench
    }

    /// 获取进程内 L3 审批中心句柄。
    pub fn approval_hub(&self) -> &Arc<DesktopApprovalHub> {
        &self.approval_hub
    }

    /// 获取进程内 AI 卡片反馈中心句柄。
    pub fn feedback_hub(&self) -> &Arc<DesktopFeedbackHub> {
        &self.feedback_hub
    }

    /// 获取桌面端内部 `DesktopUi` 渠道命令调度器。
    pub fn desktop_dispatcher(&self) -> &Arc<CommandDispatcher> {
        &self.desktop_dispatcher
    }

    /// 派生供 `127.0.0.1:<port>` 本机 CLI API 使用的 `LocalHttpApi` 调度器（共享桌面 L3 弹窗，物理禁伪造审批）。
    pub fn local_http_dispatcher(&self) -> Arc<CommandDispatcher> {
        Arc::new(
            self.desktop_dispatcher
                .for_channel(DispatchChannel::LocalHttpApi),
        )
    }

    /// 当前正在执行流式推理或工具循环的活跃会话数。
    pub fn active_session_count(&self) -> usize {
        self.active_turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// 进程内提交真人类对 L3 红框弹窗的决议（仅限 Tauri 进程内调用）。
    pub fn resolve_l3_approval(&self, request_id: &str, decision: L3Decision) -> DmcResult<bool> {
        self.approval_hub.resolve_l3_approval(request_id, decision)
    }

    /// 进程内提交玩家对 AI 交互卡片的反馈（仅限 Tauri 进程内调用）。
    pub fn resolve_ai_feedback(
        &self,
        request_id: &str,
        decision: FeedbackDecision,
        selected_items: Option<Vec<String>>,
    ) -> DmcResult<bool> {
        self.feedback_hub
            .resolve_ai_feedback(request_id, decision, selected_items)
    }

    /// 统一执行桌面端命令请求：`ai.*` 路由至内置 AI 工作台，其余转发至核心 `DesktopUi` 调度器。
    pub async fn invoke_desktop(
        &self,
        mut req: CallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<Value> {
        let lower = req.command.to_ascii_lowercase();
        if is_forbidden_http_command(&lower)
            || lower.contains("resolve_l3")
            || lower.contains("resolve_feedback")
            || lower.contains("resolve_ai_feedback")
        {
            return Err(DmcError::approval_denied(
                "审批与卡片决议仅允许由桌面进程内专用接口提交。",
            ));
        }
        if !req.command.starts_with("ai.") {
            return self.desktop_dispatcher.dispatch(req, cancel).await;
        }
        if req.params.is_null() {
            req.params = Value::Object(Default::default());
        }
        if !req.params.is_object() {
            return Err(DmcError::invalid_params("params 必须是 JSON 对象。"));
        }
        let redactor = self.core.redactor();
        match crate::desktop_ai_ops::dispatch_ai_command(self, &req.command, req.params, cancel)
            .await
        {
            Ok(mut value) => {
                redact_value(redactor, RedactionExit::ToolResult, &mut value)?;
                Ok(value)
            }
            Err(mut err) => {
                err.message = redactor.redact_for_exit(RedactionExit::ToolResult, &err.message);
                err.hint = err
                    .hint
                    .map(|h| redactor.redact_for_exit(RedactionExit::ToolResult, &h));
                Err(err)
            }
        }
    }
}
