//! 将玩家确认的卡片内容绑定到工具提交。

use dmc_core::mc::clones::{
    evaluate_partial_selection, CloneApplyRequest, ExpectedCloneApplyEntry,
};
use dmc_core::{DmcError, DmcResult, RiskLevel};

use super::{execute, feedback, params, BatchContext, StreamToolCall, ToolBatchScheduler};
use crate::cards::{AiCard, ApprovalCard, CloneDiffCard};

impl ToolBatchScheduler {
    /// 校验调用目标、绑定批准的差异并派发工具。
    pub(super) async fn authorize_and_execute(
        &self,
        turn: &BatchContext<'_>,
        call: &StreamToolCall,
        name: &str,
        target: DmcResult<params::Target>,
    ) -> DmcResult<execute::Executed> {
        let target = target?;
        if name == "mc.launch" {
            super::launch::check_workflow_launch(
                turn,
                target.instance.as_deref().unwrap_or_default(),
                target.clone.as_deref(),
            )?;
        }
        let args = &call.arguments;
        let risk = params::risk(&self.core, name, args, &target)?;
        let mut apply_request = None;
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
        self.execute(turn, name, args, target, apply_request).await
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
