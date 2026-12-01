//! 桌面端 Tauri 进程内总控门面（`DesktopBridge`）与物理不可伪造审批中心（`INV-03`）。
//!
//! - `DesktopApprovalHub` 与 `DesktopFeedbackHub` 将 L3 60 秒红框确认及 AI 4 类交互卡片发布到 `EventBus`；
//! - `resolve_l3_approval` 与 `resolve_ai_feedback` **仅作为进程内 Rust 方法暴露给 Tauri 窗口命令**，
//!   绝不进入 `invoke_desktop`、`CommandDispatcher` 或本机 HTTP `/v1/call`，物理杜绝外部伪造审批。

mod hubs;
mod requests;

/// 桌面宿主可订阅和补查的审批与 AI 反馈类型。
pub use hubs::{
    DesktopAiFeedbackEvent, DesktopApprovalHub, DesktopFeedbackHub, DesktopL3ApprovalEvent,
    TOPIC_AI_FEEDBACK_REQUESTED, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED,
};

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};

use dmc_core::mc::InstanceSubdirKind;
use dmc_core::security::RedactionExit;
use dmc_core::{
    is_forbidden_http_command, AppCore, CallRequest, CommandDispatcher, DispatchChannel, DmcError,
    DmcResult, L3ApprovalHandler, L3Decision,
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::cards::FeedbackChannel;
use crate::diary::{redact_value, FeedbackDecision};
use crate::AiWorkbench;

/// 会话级排他操作槽位（统一互斥流式运行、压缩/撤回维护与会话删除）。
pub(crate) enum SessionOpState {
    /// 正在执行模型轮次，持有可由 `ai.cancel` 触发的取消令牌。
    Running(CancellationToken),
    /// 正在执行压缩或撤回维护。
    Maintenance,
    /// 正在排他删除会话日记与外置产物。
    Deleting,
}

/// 供 Tauri 桌面端直接持有的统一总控门面，收敛核心命令、`ai.*` 指令与不可伪造进程内审批。
#[derive(Clone)]
pub struct DesktopBridge {
    /// 应用核心。
    pub(crate) core: Arc<AppCore>,
    /// 会话与运行入口。
    pub(crate) workbench: Arc<AiWorkbench>,
    /// 桌面核心命令调度器。
    pub(crate) desktop_dispatcher: Arc<CommandDispatcher>,
    /// 进程内 L3 审批中心。
    pub(crate) approval_hub: Arc<DesktopApprovalHub>,
    /// 进程内 AI 反馈中心。
    pub(crate) feedback_hub: Arc<DesktopFeedbackHub>,
    /// 会话级排他操作登记表（运行 / 维护 / 删除）。
    pub(crate) session_ops: Arc<StdMutex<BTreeMap<String, SessionOpState>>>,
    /// 跨列表刷新共享的日记摘要。
    pub(crate) summaries: Arc<crate::diary_resume::summary::SummaryCache>,
    in_flight_requests: Arc<StdMutex<BTreeMap<String, CancellationToken>>>,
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
        crate::desktop_ai_ops::retry_at_startup(&core);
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
            session_ops: Arc::new(StdMutex::new(BTreeMap::new())),
            summaries: Arc::default(),
            in_flight_requests: Arc::new(StdMutex::new(BTreeMap::new())),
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
        self.session_ops
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|op| matches!(op, SessionOpState::Running(_)))
            .count()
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

    /// 补查仍可响应的 L3 审批弹窗。
    pub fn pending_l3_approvals(&self) -> Vec<DesktopL3ApprovalEvent> {
        self.approval_hub.pending_l3_approvals()
    }

    /// 补查未决的 AI 交互卡片。
    pub fn pending_ai_feedbacks(&self) -> Vec<DesktopAiFeedbackEvent> {
        self.feedback_hub.pending_ai_feedbacks()
    }

    /// 供桌面宿主原生「打开目录」按钮使用，仅返回沙盒内校验后的真实路径，不进入 AI 工具出口。
    pub fn resolve_instance_subdir_host(
        &self,
        instance_id: &str,
        kind: InstanceSubdirKind,
    ) -> DmcResult<PathBuf> {
        self.core.resolve_instance_subdir(instance_id, kind)
    }

    /// 由桌面宿主核销原生目录选择票据后更新 DataRoot。
    pub async fn apply_os_picked_data_root(
        &self,
        data_root: Option<PathBuf>,
        cancel: CancellationToken,
    ) -> DmcResult<dmc_core::AppConfig> {
        self.desktop_dispatcher
            .apply_os_picked_data_root(data_root, cancel)
            .await
    }

    /// 由桌面宿主提供可信会话 ID，在既有会话内读取产物。
    pub async fn invoke_desktop_for_session(
        &self,
        req: CallRequest,
        session_id: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Value> {
        self.invoke_desktop_for_session_with_call_id(req, session_id, cancel, None)
            .await
    }

    /// 由桌面宿主提供可信会话 ID 与可选 `call_id`，在既有会话内读取产物或派发命令。
    pub async fn invoke_desktop_for_session_with_call_id(
        &self,
        req: CallRequest,
        session_id: &str,
        cancel: CancellationToken,
        call_id: Option<&str>,
    ) -> DmcResult<Value> {
        if req.command != "artifact.read" {
            return self.invoke_desktop_with_call_id(req, cancel, call_id).await;
        }
        let workbench = Arc::clone(&self.workbench);
        let id = session_id.to_owned();
        crate::blocking::run(move || workbench.validate_registered_session(&id)).await?;
        self.desktop_dispatcher
            .dispatch_for_session_with_call_id(req, cancel, session_id, call_id)
            .await
    }

    /// 统一执行桌面端命令请求：`ai.*` 路由至内置 AI 工作台，其余转发至核心 `DesktopUi` 调度器。
    pub async fn invoke_desktop(
        &self,
        req: CallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<Value> {
        self.invoke_desktop_with_call_id(req, cancel, None).await
    }

    /// 统一执行带可选 `call_id` 的桌面端命令请求（透传 `call_id` 供任务中心精确单行取消）。
    pub async fn invoke_desktop_with_call_id(
        &self,
        mut req: CallRequest,
        cancel: CancellationToken,
        call_id: Option<&str>,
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
            return self
                .desktop_dispatcher
                .dispatch_with_call_id(req, cancel, call_id)
                .await;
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
