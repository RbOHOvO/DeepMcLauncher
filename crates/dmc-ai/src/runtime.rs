//! 持久会话、流式模型推理、闭合工具循环、快捷撤回与任务熔断。

mod memory;
mod session;

use std::sync::Arc;
use std::time::Instant;

use dmc_core::commands::L3ApprovalHandler;
use dmc_core::{AiProfileMeta, AppCore, DmcError, DmcResult, ErrorCode, RedactedSecret};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use crate::cards::{
    AiCard, AutoDenyFeedbackChannel, BlueprintCard, CircuitBreakerCard, CloneDiffCard,
    FeedbackChannel, FeedbackReply,
};
use crate::compaction::{LoopGuard, LoopStopReason, ToolFailure};
use crate::diary::{now, DiaryEvent, FeedbackDecision, SessionScope, ToolResultStatus};
use crate::diary_resume::{read_session, ResumedSession};
use crate::llm::{build_chat_request, ChatTurn, LlmClient, UsageStats};
use crate::llm_sse::StreamToolCall;
use crate::prompt::HostSummary;
use crate::scheduler::{feedback, ToolBatch, ToolBatchScheduler};
use crate::tools::FrozenTools;
use crate::undo::{execute_turn_undo, TurnSnapshotRefRecord, TurnUndoOutcome, TurnUndoTracker};

/// 启动或继续一个会话轮次所需的可信输入。
#[derive(Clone, Debug)]
pub struct RunTurnRequest {
    /// 已分配的会话 ID。
    pub session_id: String,
    /// 全局或正式实例作用域。
    pub scope: SessionScope,
    /// 玩家输入。
    pub text: String,
    /// 一键修复附带的可选运行 ID。
    pub attached_run_id: Option<String>,
    /// 当前轮使用的配置档 ID，省略时使用启用的主模型。
    pub profile_id: Option<String>,
    /// 宿主采集的开聊硬件快照，旧会话沿用初始记录。
    pub host_summary: Option<HostSummary>,
}

/// 玩家轮次的最终状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunTurnStatus {
    /// 模型正常给出最终答复。
    Completed,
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
#[derive(Clone, Debug)]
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

/// 由桌面宿主调用的 DeepMinecraft 内置智能体。
#[derive(Clone)]
pub struct AiWorkbench {
    core: Arc<AppCore>,
    tools: FrozenTools,
    scheduler: ToolBatchScheduler,
    feedback: Arc<dyn FeedbackChannel>,
}

impl AiWorkbench {
    /// 绑定应用核心，冻结所有会话共用的工具定义。
    pub fn new(core: Arc<AppCore>) -> Self {
        let tools = FrozenTools::build_default();
        Self {
            scheduler: ToolBatchScheduler::new(Arc::clone(&core), tools.clone()),
            core,
            tools,
            feedback: Arc::new(AutoDenyFeedbackChannel),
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

    /// 持锁复核并撤回一段连续的正式实例写入。
    pub async fn undo_turn(
        &self,
        turn_ref: &mut TurnSnapshotRefRecord,
    ) -> DmcResult<TurnUndoOutcome> {
        execute_turn_undo(&self.core, turn_ref).await
    }

    /// 对比副本并重新评估玩家勾选后的试跑验证状态。
    pub async fn evaluate_clone_diff_card(
        &self,
        clone_id: &str,
        selected_paths: Option<&[String]>,
    ) -> DmcResult<CloneDiffCard> {
        let mut card = CloneDiffCard::new(self.core.diff_instance_clone(clone_id).await?);
        card.selection = card.evaluate_selection(selected_paths);
        Ok(card)
    }

    /// 在打开的会话中请求玩家确认整合包蓝图。
    pub async fn confirm_blueprint(
        &self,
        session: &mut ResumedSession,
        turn_id: &str,
        blueprint: BlueprintCard,
        cancel: CancellationToken,
    ) -> DmcResult<FeedbackReply> {
        let Some(DiaryEvent::SessionMeta { session_id, .. }) = session.events.first() else {
            return Err(DmcError::invalid_params("会话封面缺失"));
        };
        let req = feedback::make_request(session_id, turn_id, AiCard::Blueprint(blueprint));
        let reply = feedback::request(
            &self.core,
            &Mutex::new(&mut session.diary),
            self.feedback.as_ref(),
            req,
            &cancel,
        )
        .await;
        session.events = read_session(session.diary.path())?;
        reply
    }

    /// 执行完整玩家轮次。取消只中止模型或尚未提交的安全操作。
    pub async fn run_user_turn(
        &self,
        req: RunTurnRequest,
        cancel: CancellationToken,
    ) -> DmcResult<RunTurnOutcome> {
        let runtime = self.clone();
        tokio::spawn(async move { runtime.run_turn(req, cancel).await })
            .await
            .map_err(|_| DmcError::internal("工作台任务异常结束"))?
    }

    async fn run_turn(
        &self,
        req: RunTurnRequest,
        cancel: CancellationToken,
    ) -> DmcResult<RunTurnOutcome> {
        let (profile, key) = self.profile(req.profile_id.as_deref()).await?;
        let mut session =
            self.open_with_host(&req.scope, &req.session_id, req.host_summary.as_ref())?;
        let prompt = self.freeze_prompt(
            &req.scope,
            req.host_summary.as_ref(),
            &mut session.diary,
            &session.events,
        )?;
        let client = LlmClient::new((**self.core.redactor()).clone(), self.core.events().clone())?;
        let turn_id = format!("turn_{}", Ulid::new());
        session.diary.append(&DiaryEvent::UserInput {
            turn_id: turn_id.clone(),
            text: req.text,
            attached_run_id: req.attached_run_id,
            created_at: now(),
        })?;
        let mut guard = LoopGuard::default();
        let mut tracker = TurnUndoTracker::new(&turn_id);
        let mut usage = Vec::new();
        let mut text = String::new();
        let mut summary_only = false;
        let status = loop {
            if cancel.is_cancelled() {
                feedback::record_batch_stop(
                    &mut session.diary,
                    &turn_id,
                    FeedbackDecision::Cancelled,
                )?;
                break RunTurnStatus::Cancelled;
            }
            let mut events = read_session(session.diary.path())?;
            let progress = memory::goal_progress(&events);
            let turn = ChatTurn {
                session_id: &req.session_id,
                turn_id: &turn_id,
                diary_events: &events,
                goal_progress: progress.as_deref(),
            };
            let body = build_chat_request(&profile, &prompt, &turn, self.core.redactor())?.body;
            let tokens = input_tokens(&body);
            if let Some(checkpoint) = memory::maybe_compact(
                &self.core,
                &events,
                &req.scope,
                tokens,
                profile.context_window as usize,
            )? {
                session.diary.append(&checkpoint)?;
                events = read_session(session.diary.path())?;
            }
            let turn = ChatTurn {
                diary_events: &events,
                goal_progress: if summary_only {
                    Some("玩家已结束工具执行。总结目前结论、已提交项和待验证项。")
                } else {
                    progress.as_deref()
                },
                session_id: &req.session_id,
                turn_id: &turn_id,
            };
            let started = Instant::now();
            let completion = match client
                .stream_step(
                    &profile,
                    key.as_ref(),
                    &prompt,
                    &turn,
                    &cancel,
                    summary_only,
                )
                .await
            {
                Ok(completion) => completion,
                Err(error) if error.code == ErrorCode::Cancelled => {
                    feedback::record_batch_stop(
                        &mut session.diary,
                        &turn_id,
                        FeedbackDecision::Cancelled,
                    )?;
                    break RunTurnStatus::Cancelled;
                }
                Err(error) => return Err(error),
            };
            let response = completion.response;
            if !response.reasoning_content.is_empty() {
                session.diary.append(&DiaryEvent::AssistantReasoning {
                    turn_id: turn_id.clone(),
                    reasoning_content: response.reasoning_content,
                    duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    redacted: completion.reasoning_redacted,
                    created_at: now(),
                })?;
            }
            text = response.text;
            usage.extend(response.usage.clone());
            session.diary.append(&DiaryEvent::AssistantText {
                turn_id: turn_id.clone(),
                text: text.clone(),
                usage: response.usage,
                created_at: now(),
            })?;
            if summary_only {
                break RunTurnStatus::StoppedTurnLimit;
            }
            if response.tool_calls.is_empty() {
                break RunTurnStatus::Completed;
            }
            let batch = self
                .scheduler
                .run_batch(
                    ToolBatch {
                        session_id: &req.session_id,
                        turn_id: &turn_id,
                        calls: &response.tool_calls,
                    },
                    &mut session.diary,
                    &mut tracker,
                    cancel.clone(),
                )
                .await?;
            if let Some(decision) = batch.stopped {
                break if decision == FeedbackDecision::Cancelled {
                    RunTurnStatus::Cancelled
                } else {
                    RunTurnStatus::StoppedByFeedback(decision)
                };
            }
            if let Some(reason) =
                guard.record_tool_turn(failure(&response.tool_calls, &batch.results)?)
            {
                let is_limit = reason == LoopStopReason::SoftTurnLimit;
                let card = AiCard::CircuitBreaker(CircuitBreakerCard {
                    message: if is_limit {
                        "已达到本次工具轮数，请选择继续或总结。"
                    } else {
                        "连续四轮出现相同工具错误，已暂停操作。"
                    }
                    .into(),
                    extra_turns: is_limit.then_some(30),
                });
                let reply = feedback::request(
                    &self.core,
                    &Mutex::new(&mut session.diary),
                    self.feedback.as_ref(),
                    feedback::make_request(&req.session_id, &turn_id, card),
                    &cancel,
                )
                .await?;
                if reply.decision == FeedbackDecision::Cancelled {
                    break RunTurnStatus::Cancelled;
                }
                if !is_limit {
                    break RunTurnStatus::StoppedNoProgress;
                }
                if reply.decision == FeedbackDecision::Approved {
                    guard.grant_extra_turns(30);
                } else {
                    summary_only = true;
                }
            }
        };
        Ok(RunTurnOutcome {
            turn_id,
            status,
            text,
            usage,
            turn_snapshot_refs: tracker.anchors().cloned().collect(),
        })
    }

    async fn profile(
        &self,
        id: Option<&str>,
    ) -> DmcResult<(AiProfileMeta, Option<RedactedSecret>)> {
        let config = self.core.config_snapshot().await;
        if !config.ai_enabled {
            return Err(DmcError::invalid_params("AI 工作台未启用"));
        }
        let profile = config
            .ai_profiles
            .into_iter()
            .find(|profile| {
                id.map_or(profile.is_active && profile.role == "primary", |id| {
                    profile.id == id
                })
            })
            .ok_or_else(|| DmcError::not_found("未找到模型配置"))?;
        let key = if profile.cred_key.is_empty() {
            None
        } else {
            self.core.vault()?.get(&profile.cred_key)?
        };
        Ok((profile, key))
    }
}

fn failure(calls: &[StreamToolCall], results: &[DiaryEvent]) -> DmcResult<Option<ToolFailure>> {
    let mut errors = Vec::new();
    for (call, result) in calls.iter().zip(results) {
        let DiaryEvent::ToolResult {
            status: ToolResultStatus::Error,
            content,
            ..
        } = result
        else {
            return Ok(None);
        };
        errors.push(serde_json::json!({
            "tool": call.name, "arguments": call.arguments, "code": content["error"]["code"],
        }));
    }
    if errors.is_empty() {
        return Ok(None);
    }
    ToolFailure::new("batch", serde_json::Value::Array(errors), "TOOL_FAILURE").map(Some)
}

fn input_tokens(body: &serde_json::Value) -> usize {
    let encoded = body.to_string();
    let ascii = encoded.bytes().filter(u8::is_ascii).count();
    let others = encoded.chars().filter(|ch| !ch.is_ascii()).count();
    ascii.div_ceil(4) + others
}
