//! 统一命令入口，管理调用渠道、一次性确认、桌面审批与工具出口脱敏。

mod handlers;
mod handlers_config;
mod handlers_content;
mod handlers_gui;
mod handlers_install;
mod handlers_m3;
mod schema;
mod schema_gui;
#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use async_trait::async_trait;
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, MutexGuard};
use tokio_util::sync::CancellationToken;

use crate::mc::InstanceSubdirKind;
use crate::security::{evaluate_risk, RedactionExit, Redactor, RiskTarget};
use crate::storage::validate_id;
use crate::{AppCore, CallRequest, DmcError, DmcResult, ErrorCode, RiskLevel};

/// 命令参数与离线能力的架构导出。
pub use schema::export_command_schemas;

const APPROVAL_TIMEOUT_SECS: u64 = 60;
const CONFIRM_TTL_SECS: u64 = 300;

/// 命令的可信入口，由宿主构造调度器时指定。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DispatchChannel {
    /// 桌面进程内界面调用。
    DesktopUi,
    /// 已认证的本机 HTTP 调用。
    LocalHttpApi,
    /// 持有应用锁的离线命令行调用。
    OfflineCli,
}

/// 提交给进程内桌面审批处理器的请求。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct L3ApprovalRequest {
    /// 调用渠道。
    pub channel: DispatchChannel,
    /// 正在等待审批的命令。
    pub command: String,
    /// 实际操作目标的脱敏摘要。
    pub target_summary: String,
    /// 对目标影响的说明。
    pub risk_summary: String,
    /// 服务端固定的倒计时秒数。
    pub fixed_timeout_secs: u64,
}

impl L3ApprovalRequest {
    /// 宿主失联时的兜底等待，给桌面审批中心留出先行裁决的时间。
    pub fn safety_timeout(&self) -> Duration {
        Duration::from_secs(self.fixed_timeout_secs.saturating_add(5))
    }
}

/// 桌面端对本次 L3 请求作出的决议。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum L3Decision {
    /// 玩家确认执行。
    Approved,
    /// 玩家拒绝执行。
    Denied,
    /// 倒计时到期。
    Timeout,
}

/// 由桌面宿主实现的进程内玩家审批通道。
#[async_trait]
pub trait L3ApprovalHandler: Send + Sync {
    /// 显示倒计时弹窗并等待本次请求的决议。
    async fn request_approval(&self, req: L3ApprovalRequest) -> DmcResult<L3Decision>;
}

/// 识别禁止经本机 HTTP 提交的内部审批决议命令。
pub fn is_forbidden_http_command(command: &str) -> bool {
    let name = command.to_ascii_lowercase();
    "approve|approval|confirm_l3|confirm-l3|confirm.l3|l3.confirm"
        .split('|')
        .any(|pat| name.contains(pat))
}

/// 三端共用的核心指令调度器。
#[derive(Clone)]
pub struct CommandDispatcher {
    core: AppCore,
    channel: DispatchChannel,
    approval: Option<Arc<dyn L3ApprovalHandler>>,
    instance_config: Arc<Mutex<()>>,
    device_sessions: Arc<handlers_gui::DeviceAuthSessions>,
}

impl CommandDispatcher {
    /// 绑定核心与可信渠道，初始不接入桌面审批处理器。
    pub fn new(core: AppCore, channel: DispatchChannel) -> Self {
        Self {
            core,
            channel,
            approval: None,
            instance_config: Arc::new(Mutex::new(())),
            device_sessions: Arc::default(),
        }
    }

    /// 接入桌面进程内的审批处理器。
    pub fn with_l3_approval_handler(mut self, approval: Arc<dyn L3ApprovalHandler>) -> Self {
        self.approval = Some(approval);
        self
    }

    /// 派生共享核心和审批处理器的另一调用渠道。
    pub fn for_channel(&self, channel: DispatchChannel) -> Self {
        Self {
            channel,
            ..self.clone()
        }
    }

    /// 获取已绑定的应用核心，供宿主订阅同一事件总线。
    pub fn core(&self) -> &AppCore {
        &self.core
    }

    /// 执行统一请求并在返回前脱敏结果与错误。
    pub async fn dispatch(&self, req: CallRequest, cancel: CancellationToken) -> DmcResult<Value> {
        self.dispatch_bound(req, cancel, None).await
    }

    /// 为可信宿主派发命令，并为产物分页绑定当前会话。
    pub async fn dispatch_for_session(
        &self,
        req: CallRequest,
        cancel: CancellationToken,
        session_id: &str,
    ) -> DmcResult<Value> {
        self.dispatch_bound(req, cancel, Some(session_id)).await
    }

    async fn dispatch_bound(
        &self,
        req: CallRequest,
        cancel: CancellationToken,
        session_id: Option<&str>,
    ) -> DmcResult<Value> {
        match self.execute(req, cancel, session_id).await {
            Ok(value) => Ok(redact_value(self.core.redactor(), value)),
            Err(mut error) => {
                error.message = self.redact(&error.message);
                error.hint = error.hint.map(|hint| self.redact(&hint));
                Err(error)
            }
        }
    }

    async fn execute(
        &self,
        mut req: CallRequest,
        cancel: CancellationToken,
        session_id: Option<&str>,
    ) -> DmcResult<Value> {
        if self.channel == DispatchChannel::LocalHttpApi && is_forbidden_http_command(&req.command)
        {
            return Err(DmcError::approval_denied("审批决议只能由桌面界面提交。"));
        }
        if req.command.starts_with("ai.") {
            return Err(match self.channel {
                DispatchChannel::OfflineCli => DmcError::gui_not_connected("请打开桌面工作台。"),
                _ => DmcError::not_found("此命令由 M3 桌面工作台提供。"),
            });
        }
        check_cancel(&cancel)?;
        if req.params.is_null() {
            req.params = Value::Object(Default::default());
        }
        if !req.params.is_object() {
            return Err(DmcError::invalid_params("params 必须是 JSON 对象。"));
        }
        let confirmed = match req.confirm_token.as_deref() {
            Some(token) => self.consume_confirmation(&req, token)?,
            None => false,
        };
        schema::execute(Invocation {
            dispatcher: self,
            request: &req,
            cancel,
            confirmed,
            session_id,
        })
        .await
    }

    fn consume_confirmation(&self, req: &CallRequest, token: &str) -> DmcResult<bool> {
        let invalid = || DmcError::invalid_params("确认口令无效、过期、已使用或与本次参数不符。");
        if token.len() != 32 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        let stored = self.core.db()?.consume_once(&format!("confirm:{token}"))?;
        let record = stored
            .and_then(|value| serde_json::from_str::<Confirmation>(&value).ok())
            .ok_or_else(invalid)?;
        if record != Confirmation::for_request(req)? {
            return Err(invalid());
        }
        Ok(true)
    }

    fn redact(&self, text: &str) -> String {
        self.core
            .redactor()
            .redact_for_exit(RedactionExit::ToolResult, text)
    }
}

#[derive(Deserialize, Serialize, PartialEq)]
struct Confirmation {
    command: String,
    params_sha256: String,
}

impl Confirmation {
    fn for_request(req: &CallRequest) -> DmcResult<Self> {
        Ok(Self {
            command: req.command.clone(),
            params_sha256: hex::encode(Sha256::digest(serde_json::to_vec(&canonical_json(
                req.params.clone(),
            ))?)),
        })
    }
}

struct Invocation<'a> {
    dispatcher: &'a CommandDispatcher,
    request: &'a CallRequest,
    cancel: CancellationToken,
    confirmed: bool,
    session_id: Option<&'a str>,
}

impl Invocation<'_> {
    fn core(&self) -> &AppCore {
        self.dispatcher.core()
    }

    async fn lock_instance_config(&self) -> DmcResult<MutexGuard<'_, ()>> {
        // 防止命令在启动审批复核与核心读取配置之间换入另一份启动设置。
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(cancelled()),
            lock = self.dispatcher.instance_config.lock() => Ok(lock),
        }
    }

    async fn authorize(&self, risk: RiskLevel, target: &str, summary: &str) -> DmcResult<()> {
        check_cancel(&self.cancel)?;
        match risk {
            RiskLevel::Safe => Ok(()),
            RiskLevel::Confirm if self.confirmed => Ok(()),
            RiskLevel::Confirm => Err(self.issue_confirmation(summary)?),
            RiskLevel::Critical => self.request_l3(target, summary).await,
        }
    }

    fn issue_confirmation(&self, summary: &str) -> DmcResult<DmcError> {
        let db = self.core().db()?;
        db.cleanup_expired()?;
        let mut bytes = [0; 16];
        OsRng.fill_bytes(&mut bytes);
        let token = hex::encode(bytes);
        db.set_with_ttl(
            &format!("confirm:{token}"),
            &serde_json::to_string(&Confirmation::for_request(self.request)?)?,
            Some(CONFIRM_TTL_SECS),
        )?;
        Ok(DmcError::confirmation_required(summary).with_hint(format!(
            "请先让操作者确认。confirm_token={token}，5 分钟内有效。"
        )))
    }

    async fn request_l3(&self, target: &str, summary: &str) -> DmcResult<()> {
        let dispatcher = self.dispatcher;
        let disconnected = || DmcError::gui_not_connected("该操作需要在桌面窗口内确认。");
        if dispatcher.channel == DispatchChannel::OfflineCli {
            return Err(disconnected());
        }
        let approval = dispatcher.approval.as_ref().ok_or_else(disconnected)?;
        let request = L3ApprovalRequest {
            channel: dispatcher.channel,
            command: self.request.command.clone(),
            target_summary: dispatcher.redact(target),
            risk_summary: dispatcher.redact(summary),
            fixed_timeout_secs: APPROVAL_TIMEOUT_SECS,
        };
        let decision = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(cancelled()),
            result = tokio::time::timeout(request.safety_timeout(), approval.request_approval(request)) =>
                result.unwrap_or(Ok(L3Decision::Timeout))?,
        };
        check_cancel(&self.cancel)?;
        match decision {
            L3Decision::Approved => Ok(()),
            L3Decision::Denied => Err(DmcError::approval_denied("玩家拒绝了本次审批。")),
            L3Decision::Timeout => Err(DmcError::approval_timeout("桌面审批已超时（60 秒）。")),
        }
    }
}

async fn authorize_instance(
    ctx: &Invocation<'_>,
    id: &str,
    save: Option<&str>,
    summary: &str,
) -> DmcResult<()> {
    validate_id(id)?;
    let relative = save
        .map(|name| {
            if name.is_empty() || name.contains(['/', '\\']) || matches!(name, "." | "..") {
                return Err(DmcError::sandbox_violation("存档名必须是单个目录名。"));
            }
            Ok(PathBuf::from("saves").join(name))
        })
        .transpose()?;
    let root = match ctx
        .core()
        .resolve_instance_subdir(id, InstanceSubdirKind::Root)
    {
        Ok(root) => root,
        Err(error)
            if error.code == ErrorCode::NotFound
                && ctx.dispatcher.channel == DispatchChannel::OfflineCli =>
        {
            return ctx.authorize(RiskLevel::Critical, id, summary).await;
        }
        Err(error) => return Err(error),
    };
    let risk = evaluate_risk(
        &ctx.request.command,
        RiskTarget::Instance {
            root: &root,
            relative: relative.as_deref(),
            is_clone: false,
        },
    )?;
    let target = relative.map_or(root.clone(), |rel| root.join(rel));
    ctx.authorize(risk, &target.display().to_string(), summary)
        .await
}

fn cancelled() -> DmcError {
    DmcError::cancelled("命令已取消。")
}

fn check_cancel(cancel: &CancellationToken) -> DmcResult<()> {
    (!cancel.is_cancelled()).then_some(()).ok_or_else(cancelled)
}

fn canonical_json(value: Value) -> Value {
    match value {
        Value::Object(entries) => {
            let ordered: BTreeMap<_, _> = entries
                .into_iter()
                .map(|(k, v)| (k, canonical_json(v)))
                .collect();
            Value::Object(ordered.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical_json).collect()),
        other => other,
    }
}

fn redact_value(redactor: &Redactor, value: Value) -> Value {
    let redact = |text: &str| redactor.redact_for_exit(RedactionExit::ToolResult, text);
    match value {
        Value::String(text) => Value::String(redact(&text)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| redact_value(redactor, v))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(k, v)| (redact(&k), redact_value(redactor, v)))
                .collect(),
        ),
        other => other,
    }
}
