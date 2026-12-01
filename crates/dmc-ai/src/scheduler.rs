//! 工具批次安检、目标读写屏障、真实结账与脱敏产物外置。

mod artifact_page;
mod authorization;
mod barrier;
mod batch;
mod evidence;
mod evidence_io;
mod execute;
pub(crate) mod execute_compact;
mod execute_core;
mod execute_files;
mod execute_mc;
mod execute_mcp;
/// 反馈卡片登记、结账及界面事件。
pub(crate) mod feedback;
mod install;
mod launch;
mod launcher_schema;
mod mutation;
mod params;
mod policy;
mod policy_meta;
mod repair_gate;
mod sandbox_gate;
mod settlement;
mod web_html;
pub(crate) mod web_tools;
mod web_url;

use std::{
    collections::BTreeSet,
    sync::{atomic::AtomicBool, Arc},
};

use dmc_core::commands::{CommandDispatcher, DispatchChannel, L3ApprovalHandler};
use dmc_core::storage::validate_id;
use dmc_core::{AppCore, DmcError, DmcResult};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::cards::{AutoDenyFeedbackChannel, FeedbackChannel};
use crate::diary::{DiaryEvent, FeedbackDecision, SessionDiary};
use crate::llm_sse::StreamToolCall;
use crate::runtime::HarnessMode;
use crate::tools::FrozenTools;
use crate::undo::TurnUndoTracker;

/// 调度时由可信路径或运行记录解析的资源键。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TargetKey {
    /// 与具体版本无关。
    Global,
    /// 一个正式实例。
    Instance(String),
    /// 一个隔离测试副本。
    Clone(String),
}

/// 对目标施加的批次屏障类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessMode {
    /// 可与同一目标的前序连续查询并行。
    ReadOnly,
    /// 等待前序读写结束后独占目标。
    Mutating,
}

/// 本批次与可信日记绑定的标识及模型调用。
pub struct ToolBatch<'a> {
    /// 由工作台打开的可信会话 ID。
    pub session_id: &'a str,
    /// 对应的玩家轮次。
    pub turn_id: &'a str,
    /// 模型原始发射顺序的调用。
    pub calls: &'a [StreamToolCall],
}

/// 已闭合批次和需要暂停继续生成的玩家决定。
#[derive(Debug)]
pub struct ToolBatchOutcome {
    /// 按发射顺序排列的真实或合成结账事件。
    pub results: Vec<DiaryEvent>,
    /// 本批首个拒绝、超时或取消。
    pub stopped: Option<FeedbackDecision>,
    /// 冻结目录中有调用在执行期失去授权，当前轮须在整批结账后直接早停。
    pub(crate) mcp_revoked: bool,
    /// 是否有正式实例写入推进了修订号。
    pub(crate) advanced_revision: bool,
}

/// 判断该调用是否属于产生实质状态推进的写操作（供 `LoopGuard` 区分只读/进度调用与真实进展）。
pub(crate) fn is_mutating_call(call: &StreamToolCall) -> bool {
    let cmd = params::command(call);
    let (effective, params) = policy::effective_command(&cmd, &call.arguments);
    !policy::is_read_only_command(effective, params)
}

/// 通过可信核心执行冻结工具，统一审批和出口。
#[derive(Clone)]
pub struct ToolBatchScheduler {
    core: Arc<AppCore>,
    dispatcher: CommandDispatcher,
    tools: FrozenTools,
    feedback: Arc<dyn FeedbackChannel>,
    l3: Option<Arc<dyn L3ApprovalHandler>>,
}

impl ToolBatchScheduler {
    /// 绑定核心与冻结工具，默认拒绝需要互动的动作。
    pub fn new(core: Arc<AppCore>, tools: FrozenTools) -> Self {
        Self {
            dispatcher: CommandDispatcher::new((*core).clone(), DispatchChannel::AiAgent),
            core,
            tools,
            feedback: Arc::new(AutoDenyFeedbackChannel),
            l3: None,
        }
    }

    /// 派生持有指定冻结工具表（含会话已启用 MCP 工具）的轻量调度器副本。
    pub(crate) fn with_tools(&self, tools: FrozenTools) -> Self {
        let mut next = self.clone();
        next.tools = tools;
        next
    }

    /// 接入桌面 L2 卡片反馈。
    pub fn with_feedback_channel(mut self, feedback: Arc<dyn FeedbackChannel>) -> Self {
        self.feedback = feedback;
        self
    }

    /// 接入桌面 L3 红框确认渠道。
    pub fn with_l3_approval_handler(mut self, handler: Arc<dyn L3ApprovalHandler>) -> Self {
        self.dispatcher = self
            .dispatcher
            .with_l3_approval_handler(Arc::clone(&handler));
        self.l3 = Some(handler);
        self
    }

    /// 记录整批调用后派发，等待所有已开始的操作，再按发射序结账。
    pub async fn run_batch(
        &self,
        batch: ToolBatch<'_>,
        diary: &mut SessionDiary,
        undo: &mut TurnUndoTracker,
        cancel: CancellationToken,
    ) -> DmcResult<ToolBatchOutcome> {
        self.run_workflow_batch(batch, diary, undo, cancel, None)
            .await
    }

    /// 执行带有可信崩溃排错上下文的工具批次。
    pub(crate) async fn run_workflow_batch(
        &self,
        batch: ToolBatch<'_>,
        diary: &mut SessionDiary,
        undo: &mut TurnUndoTracker,
        cancel: CancellationToken,
        repair: Option<&CrashRepair>,
    ) -> DmcResult<ToolBatchOutcome> {
        self.run_harness_batch(batch, diary, undo, cancel, repair, HarnessMode::Default)
            .await
    }

    /// 按指定权限模式执行工具批次。
    pub async fn run_harness_batch(
        &self,
        batch: ToolBatch<'_>,
        diary: &mut SessionDiary,
        undo: &mut TurnUndoTracker,
        cancel: CancellationToken,
        repair: Option<&CrashRepair>,
        mode: HarnessMode,
    ) -> DmcResult<ToolBatchOutcome> {
        validate_id(batch.session_id)?;
        if diary.path().file_stem().and_then(|stem| stem.to_str()) != Some(batch.session_id) {
            return Err(DmcError::sandbox_violation("工具批次与已打开的会话不匹配"));
        }
        let mut ids = BTreeSet::new();
        if batch
            .calls
            .iter()
            .enumerate()
            .any(|(i, call)| call.index != i || call.id.is_empty() || !ids.insert(&call.id))
        {
            return Err(DmcError::invalid_params("工具批次下标或调用 ID 无效"));
        }
        let turn = BatchContext {
            branch_clones: Default::default(),
            session: batch.session_id,
            turn: batch.turn_id,
            diary: Mutex::new(diary),
            cancel: cancel.child_token(),
            stop: Mutex::new(None),
            mcp_revoked: AtomicBool::new(false),
            repair,
            mode,
        };
        let journal_ids: Vec<_> = batch
            .calls
            .iter()
            .map(|_| format!("dmcj_{}", ulid::Ulid::new()))
            .collect();
        let names = self.journal_calls(&turn, batch.calls, &journal_ids).await?;
        let finished = self
            .execute_batch(&turn, batch.calls, &journal_ids, undo)
            .await?;
        self.settle_batch(&turn, finished, names, undo, &cancel)
            .await
    }
}

struct BatchContext<'a> {
    branch_clones: tokio::sync::OnceCell<std::collections::BTreeMap<String, String>>,
    session: &'a str,
    turn: &'a str,
    diary: Mutex<&'a mut SessionDiary>,
    cancel: CancellationToken,
    stop: Mutex<Option<FeedbackDecision>>,
    mcp_revoked: AtomicBool,
    repair: Option<&'a CrashRepair>,
    mode: HarnessMode,
}

/// 由附带运行及当前轮次创建的副本确定排错启动范围。
pub struct CrashRepair {
    /// 已核实的源实例。
    pub(crate) instance_id: Option<String>,
    /// 关联到本次排错的副本。
    pub(crate) clone_ids: BTreeSet<String>,
}

#[cfg(test)]
mod mc_harness_tests;

#[cfg(test)]
#[path = "scheduler/journal_tests.rs"]
mod journal_tests;
