//! 工具批次安检、目标读写屏障、真实结账与脱敏产物外置。

mod barrier;
mod execute;
/// 反馈卡片登记、结账及界面事件。
pub(crate) mod feedback;
mod install;
mod launch;
mod mutation;
mod params;

use std::{collections::BTreeSet, sync::Arc};

use dmc_core::commands::{CommandDispatcher, DispatchChannel, L3ApprovalHandler};
use dmc_core::security::RedactionExit;
use dmc_core::storage::{validate_id, ARTIFACT_EXTERNALIZE_THRESHOLD_BYTES};
use dmc_core::{AppCore, DmcError, DmcResult, RiskLevel};
use futures_util::future::{join_all, FutureExt};
use serde_json::json;
use tokio::sync::{oneshot, Mutex};
use tokio_util::sync::CancellationToken;

use crate::cards::{AiCard, ApprovalCard, AutoDenyFeedbackChannel, CloneDiffCard, FeedbackChannel};
use crate::diary::{
    now, redact_value, DiaryEvent, FeedbackDecision, SessionDiary, ToolResultStatus,
};
use crate::llm_sse::StreamToolCall;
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
}

/// 判断该调用是否属于产生实质状态推进的写操作（供 `LoopGuard` 区分只读/进度调用与真实进展）。
pub(crate) fn is_mutating_call(call: &StreamToolCall) -> bool {
    params::access(&params::command(call)) == AccessMode::Mutating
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
            dispatcher: CommandDispatcher::new((*core).clone(), DispatchChannel::DesktopUi),
            core,
            tools,
            feedback: Arc::new(AutoDenyFeedbackChannel),
            l3: None,
        }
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
            session: batch.session_id,
            turn: batch.turn_id,
            diary: Mutex::new(diary),
            cancel: cancel.child_token(),
            stop: Mutex::new(None),
        };
        {
            let mut diary = turn.diary.lock().await;
            for call in batch.calls {
                diary.append(&DiaryEvent::ToolCall {
                    turn_id: turn.turn.to_owned(),
                    call_id: call.id.clone(),
                    call_index: call.index,
                    tool_name: params::command(call),
                    arguments: call.arguments.clone(),
                    created_at: now(),
                })?;
            }
        }
        let queued: Vec<_> = batch
            .calls
            .iter()
            .map(|call| {
                let command = params::command(call);
                let target = params::validate(&self.tools, &call.name, &call.arguments)
                    .and_then(|()| params::resolve(&self.core, &command, &call.arguments));
                (call, command, target)
            })
            .collect();

        let dependencies = barrier::dependencies(queued.iter().map(|(_, name, target)| {
            (
                target.as_ref().map_or(&[] as &[_], |target| &target.keys),
                params::access(name),
            )
        }));
        let (senders, receivers): (Vec<_>, Vec<_>) = (0..queued.len())
            .map(|_| {
                let (tx, rx) = oneshot::channel();
                (tx, rx.shared())
            })
            .unzip();
        let jobs = queued.into_iter().zip(dependencies).zip(senders).map(
            |(((call, name, target), predecessors), finished)| {
                let turn = &turn;
                let receivers = &receivers;
                async move {
                    tokio::select! {
                        biased;
                        () = turn.cancel.cancelled() => {}
                        _ = join_all(predecessors.into_iter().map(|i| receivers[i].clone())) => {}
                    }
                    let result = self.run_call(turn, call, &name, target).await;
                    feedback::push_settled(&self.core, turn.session, turn.turn, call.index);
                    let _ = finished.send(());
                    result
                }
            },
        );
        let finished = join_all(jobs).await;
        let mut diary = turn.diary.lock().await;
        let stopped = (*turn.stop.lock().await)
            .or_else(|| cancel.is_cancelled().then_some(FeedbackDecision::Cancelled));
        if let Some(decision) = stopped {
            feedback::record_batch_stop(&mut diary, turn.turn, decision)?;
        }
        let mut results = Vec::with_capacity(finished.len());
        let mut changed = BTreeSet::new();
        for (result, mutation) in finished {
            if let Some(mutation) = mutation {
                changed.insert(mutation.instance_id.clone());
                mutation.record(undo);
            }
            diary.append(&result)?;
            feedback::push_result(&self.core, turn.session, &result);
            results.push(result);
        }
        for id in changed {
            if let Some(anchor) = undo.turn_ref(&id) {
                let event = DiaryEvent::TurnSnapshotRef(anchor.clone());
                diary.append(&event)?;
                feedback::push_result(&self.core, turn.session, &event);
            }
        }
        Ok(ToolBatchOutcome { results, stopped })
    }

    async fn run_call(
        &self,
        turn: &BatchContext<'_>,
        call: &StreamToolCall,
        name: &str,
        target: DmcResult<params::Target>,
    ) -> (DiaryEvent, Option<mutation::Receipt>) {
        let finished = if turn.cancel.is_cancelled() {
            Err(feedback::stopped_error(
                (*turn.stop.lock().await).unwrap_or(FeedbackDecision::Cancelled),
            ))
        } else {
            self.authorize_and_execute(turn, call, name, target).await
        };
        let (status, mut content, mutation) = match finished {
            Ok(done) => (ToolResultStatus::Ok, done.value, done.mutation),
            Err(mut error) => {
                if let Some(decision) = feedback::decision_for_error(error.code) {
                    let mut stop = turn.stop.lock().await;
                    let cause = *stop.get_or_insert(decision);
                    if decision == FeedbackDecision::Cancelled && cause != decision {
                        error = feedback::stopped_error(cause);
                    }
                    turn.cancel.cancel();
                }
                (
                    feedback::error_status(error.code),
                    json!({"ok": false, "error": error}),
                    None,
                )
            }
        };
        let mut artifact_id = None;
        let err_code = content["error"]["code"].as_str().map(str::to_owned);
        if redact_value(
            self.core.redactor(),
            RedactionExit::ToolResult,
            &mut content,
        )
        .is_err()
        {
            content = json!({"summary": "工具完成，无法安全展示原始结果"});
        }
        if name != "artifact.read" {
            let body = content.as_str().map_or_else(
                || serde_json::to_string_pretty(&content).unwrap_or_default(),
                str::to_owned,
            );
            if body.len() > ARTIFACT_EXTERNALIZE_THRESHOLD_BYTES {
                content = match self.core.write_redacted_artifact(turn.session, &body).await {
                    Ok(s) => {
                        artifact_id = Some(s.artifact_id.clone());
                        let mut out = json!({
                            "artifact_id": s.artifact_id,
                            "total_lines": s.total_lines,
                            "preview_lines": s.preview_lines,
                        });
                        if let Some(code) = &err_code {
                            out["error"] = json!({"code": code});
                        }
                        out
                    }
                    Err(_) => json!({
                        "summary": "工具已结账，产物存储失败",
                        "status": status,
                        "error": err_code.map(|code| json!({"code": code})),
                    }),
                };
            }
        }
        let synthetic = matches!(
            status,
            ToolResultStatus::Cancelled
                | ToolResultStatus::ApprovalDenied
                | ToolResultStatus::ApprovalTimeout
        );
        (
            DiaryEvent::ToolResult {
                turn_id: turn.turn.to_owned(),
                call_id: call.id.clone(),
                call_index: call.index,
                status,
                synthetic,
                content,
                artifact_id,
                created_at: now(),
            },
            mutation,
        )
    }

    async fn authorize_and_execute(
        &self,
        turn: &BatchContext<'_>,
        call: &StreamToolCall,
        name: &str,
        target: DmcResult<params::Target>,
    ) -> DmcResult<execute::Executed> {
        let target = target?;
        let args = &call.arguments;
        let risk = params::risk(&self.core, name, args, &target)?;
        let mut selection = None;
        if name == "instance.apply_clone" {
            let id = target.clone.as_deref().unwrap_or_default();
            let report = self.core.diff_instance_clone(id).await?;
            let mut card = CloneDiffCard::new(report.clone());
            let proposed = args
                .get("selected_items")
                .cloned()
                .map(serde_json::from_value::<Vec<String>>)
                .transpose()?;
            card.selection = card.evaluate_selection(proposed.as_deref());
            let reply = self.ask(turn, AiCard::CloneDiff(card)).await?;
            feedback::require_approval(reply.decision)?;
            if self.core.diff_instance_clone(id).await? != report {
                return Err(DmcError::instance_busy("副本差异已变更，请重新确认"));
            }
            let requested = reply.selected_items.or(proposed);
            let evaluated =
                dmc_core::mc::clones::evaluate_partial_selection(&report, requested.as_deref());
            if requested.as_ref().is_some_and(|paths| {
                paths
                    .iter()
                    .any(|path| !evaluated.selected_paths.contains(path))
            }) {
                return Err(DmcError::invalid_params("勾选路径必须属于已确认的副本差异"));
            }
            selection = Some(evaluated.selected_paths);
        } else if risk == RiskLevel::Confirm {
            let reply = self
                .ask(
                    turn,
                    AiCard::Approval(ApprovalCard {
                        tool_name: name.to_owned(),
                        target_summary: args["rel_path"].as_str().unwrap_or_default().to_owned(),
                        risk_summary: "修改目标文件".to_owned(),
                    }),
                )
                .await?;
            feedback::require_approval(reply.decision)?;
        } else if risk == RiskLevel::Critical {
            // 目前冻结工具只允许 L3 启动审批。正式存档与宿主路径不开放给模型。
            return Err(DmcError::sandbox_violation(
                "工具不能修改正式存档或宿主路径",
            ));
        }
        if turn.cancel.is_cancelled() {
            return Err(DmcError::cancelled("工具尚未开始执行"));
        }
        self.execute(turn, name, args, target, selection).await
    }

    async fn ask(
        &self,
        turn: &BatchContext<'_>,
        card: AiCard,
    ) -> DmcResult<crate::cards::FeedbackReply> {
        feedback::request(
            &self.core,
            &turn.diary,
            self.feedback.as_ref(),
            feedback::make_request(turn.session, turn.turn, card),
            &turn.cancel,
        )
        .await
    }
}

struct BatchContext<'a> {
    session: &'a str,
    turn: &'a str,
    diary: Mutex<&'a mut SessionDiary>,
    cancel: CancellationToken,
    stop: Mutex<Option<FeedbackDecision>>,
}
