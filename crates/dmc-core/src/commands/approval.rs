//! 命令风险校验、一次性 L2 令牌签发与 L3 弹窗请求。

use super::{
    cancelled, check_cancel, command_requires_typed_confirmation, Confirmation, DispatchChannel,
    Invocation, L3ApprovalRequest, L3Decision, APPROVAL_TIMEOUT_SECS, CONFIRM_TTL_SECS,
};
use crate::{DmcError, DmcResult, RiskLevel};
use rand::{rngs::OsRng, RngCore};

impl Invocation<'_> {
    pub(super) async fn authorize(
        &self,
        risk: RiskLevel,
        target: &str,
        summary: &str,
    ) -> DmcResult<()> {
        check_cancel(&self.cancel)?;
        match risk {
            RiskLevel::Safe => Ok(()),
            RiskLevel::Confirm if self.confirmed => Ok(()),
            RiskLevel::Confirm => Err(self.issue_confirmation(summary)?),
            RiskLevel::Critical => {
                self.dispatcher
                    .authorize_critical(
                        &self.request.command,
                        self.session_id,
                        target,
                        summary,
                        &self.cancel,
                    )
                    .await
            }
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
}

impl super::CommandDispatcher {
    pub(super) fn require_approval_channel(
        &self,
    ) -> DmcResult<&std::sync::Arc<dyn super::L3ApprovalHandler>> {
        self.approval
            .as_ref()
            .filter(|_| self.channel != DispatchChannel::OfflineCli)
            .ok_or_else(|| DmcError::gui_not_connected("该操作需要在桌面窗口内确认。"))
    }

    pub(super) async fn authorize_critical(
        &self,
        command: &str,
        session_id: Option<&str>,
        target: &str,
        summary: &str,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> DmcResult<()> {
        check_cancel(cancel)?;
        let approval = self.require_approval_channel()?;
        let ai_origin = |id: Option<&str>| {
            id.filter(|_| self.channel == DispatchChannel::AiAgent)
                .map(|value| self.redact(value))
        };
        let request = L3ApprovalRequest {
            channel: self.channel,
            origin_session_id: ai_origin(session_id),
            origin_turn_id: ai_origin(
                self.ai_origin
                    .as_ref()
                    .and_then(|origin| origin.turn_id.as_deref()),
            ),
            require_typed_confirmation: command_requires_typed_confirmation(command),
            command: command.to_owned(),
            target_summary: self.redact(target),
            risk_summary: self.redact(summary),
            fixed_timeout_secs: APPROVAL_TIMEOUT_SECS,
        };
        let decision = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancelled()),
            result = tokio::time::timeout(request.safety_timeout(), approval.request_approval(request)) =>
                result.unwrap_or(Ok(L3Decision::Timeout))?,
        };
        check_cancel(cancel)?;
        match decision {
            L3Decision::Approved => Ok(()),
            L3Decision::Denied => Err(DmcError::approval_denied("玩家拒绝了本次审批。")),
            L3Decision::Timeout => Err(DmcError::approval_timeout("桌面审批已超时（60 秒）。")),
        }
    }
}
