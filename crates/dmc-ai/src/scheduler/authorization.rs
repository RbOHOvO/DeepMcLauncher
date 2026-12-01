//! 将玩家确认的卡片内容绑定到工具提交（覆盖一等内置工具、`launcher.invoke` 与外部 MCP）。

use dmc_core::mc::clones::{
    evaluate_partial_selection, CloneApplyRequest, ExpectedCloneApplyEntry,
};
use dmc_core::{DmcError, DmcResult};

use super::{
    execute, feedback, params, policy, AccessMode, BatchContext, StreamToolCall, ToolBatchScheduler,
};
use crate::cards::{AiCard, ApprovalCard, CloneDiffCard};
use crate::runtime::HarnessMode;

impl ToolBatchScheduler {
    /// 每个批次独立绑定来源，同一调度器可并发处理多个会话。
    pub(super) fn for_ai_turn(&self, turn: &BatchContext<'_>) -> Self {
        Self {
            dispatcher: self.dispatcher.for_ai_turn(turn.session, Some(turn.turn)),
            ..self.clone()
        }
    }

    /// 校验调用目标、绑定批准的差异或确认卡并派发工具。
    pub(super) async fn authorize_and_execute(
        &self,
        turn: &BatchContext<'_>,
        call: &StreamToolCall,
        name: &str,
        target: DmcResult<params::Target>,
    ) -> DmcResult<execute::Executed> {
        let target = target?;
        let args = &call.arguments;
        if let Some(binding) = self.tools.mcp_binding(name) {
            if !(binding.server_read_only && binding.read_only) {
                // 需要弹卡的操作先验当前授权，避免对已经停用的服务弹出误导性的确认。
                // 只读操作直接进入执行门禁；所有实际派发均在审批等待结束后校验。
                self.check_mcp_before_approval(turn, binding).await?;
                if turn.mode == HarnessMode::Plan {
                    return Err(DmcError::sandbox_violation(
                        "当前处于规划只读模式，禁止调用未经本地明确只读授权的外部 MCP 工具。",
                    ));
                }
            }
        } else if turn.mode == HarnessMode::Plan
            && policy::effective_access(&self.tools, name, args) == AccessMode::Mutating
        {
            return Err(DmcError::sandbox_violation(
                "当前处于规划只读模式，禁止执行修改或访问宿主机路径类工具。",
            ));
        }
        super::repair_gate::check(turn, &self.tools, name, args, &target).await?;

        let decision = policy::evaluate_gate(&self.core, &self.tools, name, args, &target).await?;
        let mut apply_request = None;
        let mut approved_l2 = false;

        match decision {
            policy::GateDecision::Allow | policy::GateDecision::DelegateCoreL3 => {}
            policy::GateDecision::CloneDiff => {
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
                let requested = reply.selected_items.or(proposed);
                let evaluated = evaluate_partial_selection(&report, requested.as_deref());
                if requested.as_ref().is_some_and(|paths| {
                    paths
                        .iter()
                        .any(|path| !evaluated.selected_paths.contains(path))
                }) {
                    return Err(DmcError::invalid_params("勾选路径必须属于已确认的副本差异"));
                }
                let expected_entries = report
                    .entries
                    .iter()
                    .filter(|entry| evaluated.selected_paths.contains(&entry.rel_path))
                    .map(|entry| (entry.rel_path.clone(), ExpectedCloneApplyEntry::from(entry)))
                    .collect();
                apply_request = Some(CloneApplyRequest {
                    clone_id: report.clone_id,
                    selected_paths: Some(evaluated.selected_paths),
                    force_overwrite_conflicts: false,
                    expected_entries: Some(expected_entries),
                    expected_trial_verified: Some(report.trial_verified),
                    expected_source_instance_id: Some(report.source_instance_id),
                    expected_all_diff_paths: Some(
                        report
                            .entries
                            .iter()
                            .map(|entry| entry.rel_path.clone())
                            .collect(),
                    ),
                });
            }
            policy::GateDecision::ConfirmL2 {
                tool_label,
                target_summary,
                risk_summary,
                auto_edit_exempt,
            } => {
                let exempt = turn.mode == HarnessMode::AutoEdit && auto_edit_exempt;
                if !exempt {
                    let reply = self
                        .ask(
                            turn,
                            AiCard::Approval(ApprovalCard {
                                tool_name: tool_label,
                                target_summary,
                                risk_summary,
                            }),
                        )
                        .await?;
                    feedback::require_approval(reply.decision)?;
                    approved_l2 = true;
                }
            }
        }
        if turn.cancel.is_cancelled() {
            return Err(DmcError::cancelled("工具尚未开始执行"));
        }
        self.execute(turn, name, args, target, apply_request, approved_l2)
            .await
    }

    pub(super) async fn ask(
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
