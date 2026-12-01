//! 持久会话、流式模型推理、闭合工具循环、快捷撤回与任务熔断。

mod client;
mod compaction_llm;
mod context;
mod frozen_prompt;
mod memory;
mod repair_facts;
pub(crate) use repair_facts::branch_clones;
mod session;
#[cfg(test)]
mod session_tools_tests;
mod turn;
mod types;
mod workflow;

use std::sync::{Arc, Mutex as StdMutex};

use dmc_core::commands::L3ApprovalHandler;
use dmc_core::{AppCore, DmcError, DmcResult};
use tokio_util::sync::CancellationToken;

use crate::cards::{AutoDenyFeedbackChannel, FeedbackChannel};
use crate::llm::LlmClient;
use crate::scheduler::ToolBatchScheduler;
use crate::tools::FrozenTools;

/// 供 `/compact` 桌面指令触发缓存友好前缀复放压缩（离线自动回退确定性提取）。
pub(crate) use compaction_llm::compact_with_prefix_replay;
#[cfg(test)]
/// 供离线测试直接检验目标进度、失败指纹、最近输入 Token 读取与连接池指纹。
pub(crate) use context::llm_pool_fingerprint as llm_pool_fingerprint_for_test;
/// 供 `/compact` 桌面指令触发确定性闭合压缩。
pub(crate) use memory::compact_now;
pub(crate) use memory::latest_prompt_tokens;
#[cfg(test)]
pub(crate) use memory::{batch_failure, goal_progress};
pub use types::{HarnessMode, RunTurnOutcome, RunTurnRequest, RunTurnStatus};

/// 由桌面宿主调用的 DeepMinecraft 内置智能体。
#[derive(Clone)]
pub struct AiWorkbench {
    core: Arc<AppCore>,
    pub(crate) presets: Arc<crate::presets::PresetStore>,
    tools: FrozenTools,
    frozen_mcp: Arc<StdMutex<frozen_prompt::RecentToolSets>>,
    scheduler: ToolBatchScheduler,
    feedback: Arc<dyn FeedbackChannel>,
    llm_pool: Arc<StdMutex<Option<(String, LlmClient)>>>,
}

impl AiWorkbench {
    /// 绑定应用核心，冻结所有会话共用的工具定义。
    pub fn new(core: Arc<AppCore>) -> Self {
        let tools = FrozenTools::build_default();
        Self {
            presets: Arc::new(crate::presets::PresetStore::new(core.clone())),
            scheduler: ToolBatchScheduler::new(Arc::clone(&core), tools.clone()),
            core,
            tools,
            frozen_mcp: Arc::default(),
            feedback: Arc::new(AutoDenyFeedbackChannel),
            llm_pool: Arc::new(StdMutex::new(None)),
        }
    }

    /// 接入桌面进程内 L3 红框确认。
    pub fn with_l3_approval_handler(mut self, handler: Arc<dyn L3ApprovalHandler>) -> Self {
        self.scheduler = self.scheduler.with_l3_approval_handler(handler);
        self
    }

    /// 接入桌面卡片与玩家反馈。
    pub fn with_feedback_channel(mut self, channel: Arc<dyn FeedbackChannel>) -> Self {
        self.scheduler = self.scheduler.with_feedback_channel(Arc::clone(&channel));
        self.feedback = channel;
        self
    }

    /// 获取共享核心句柄。
    pub fn core(&self) -> &Arc<AppCore> {
        &self.core
    }

    /// 执行完整玩家轮次。取消只中止模型或尚未提交的安全操作。
    pub async fn run_user_turn(
        &self,
        req: RunTurnRequest,
        cancel: CancellationToken,
    ) -> DmcResult<RunTurnOutcome> {
        let runtime = self.clone();
        let cancel = cancel.child_token();
        let waiter = cancel.clone().drop_guard();
        let result =
            tokio::spawn(
                async move { runtime.run_turn(req.with_repair_mode(false), cancel).await },
            )
            .await;
        waiter.disarm();
        result.map_err(|_| DmcError::internal("工作台任务异常结束"))?
    }
}
