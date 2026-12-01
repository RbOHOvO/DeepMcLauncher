//! 确认卡在派发前登记，并在未执行项结账前记录实际决议。

use std::time::Duration;

use dmc_core::security::RedactionExit;
use dmc_core::storage::ARTIFACT_EXTERNALIZE_THRESHOLD_BYTES;
use dmc_core::{AppCore, DmcError, DmcResult, ErrorCode};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use super::evidence_io::{self, ArtifactFormat};
use crate::cards::{AiCard, FeedbackChannel, FeedbackReply, FeedbackRequest};
use crate::diary::{
    now, redact_value, redact_value_tracked, DiaryEvent, FeedbackDecision, SessionDiary,
    ToolResultStatus,
};

/// 记录并等待经脱敏的反馈请求，再追加实际决议。
pub(crate) async fn request(
    core: &AppCore,
    diary: &Mutex<&mut SessionDiary>,
    channel: &dyn FeedbackChannel,
    mut request: FeedbackRequest,
    cancel: &CancellationToken,
) -> DmcResult<FeedbackReply> {
    let mut payload = serde_json::to_value(&request.card)?;
    if redact_value_tracked(core.redactor(), RedactionExit::ToolResult, &mut payload)? {
        if matches!(request.card, AiCard::TrialObservation(_)) {
            return Err(DmcError::conflict(
                "试跑反馈绑定字段需要脱敏，无法向玩家展示可验证的观测请求。",
            ));
        }
        request.card = serde::Deserialize::deserialize(&payload)?;
    }
    let kind = serde_json::to_value(request.card.kind())?;
    diary.lock().await.append(&DiaryEvent::FeedbackRequested {
        request_id: request.request_id.clone(),
        turn_id: request.turn_id.clone(),
        card_kind: kind.as_str().unwrap_or_default().to_owned(),
        payload,
        created_at: now(),
    })?;
    let child = cancel.child_token();
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Ok(FeedbackReply::new(FeedbackDecision::Cancelled)),
        result = tokio::time::timeout(
            Duration::from_secs(300), channel.request_feedback(request.clone(), child.clone()),
        ) => result.unwrap_or(Ok(FeedbackReply::new(FeedbackDecision::Timeout))),
    };
    child.cancel();
    let reply = match &result {
        Ok(reply) if !cancel.is_cancelled() => reply.clone(),
        Ok(_) => FeedbackReply::new(FeedbackDecision::Cancelled),
        Err(err) => {
            FeedbackReply::new(decision_for_error(err.code).unwrap_or(FeedbackDecision::Denied))
        }
    };
    resolved(*diary.lock().await, &request, &reply)?;
    match result {
        Err(err) if decision_for_error(err.code).is_none() => Err(err),
        _ => Ok(reply),
    }
}

/// 追加卡片的真实结账事件。
pub(crate) fn resolved(
    diary: &mut SessionDiary,
    request: &FeedbackRequest,
    reply: &FeedbackReply,
) -> DmcResult<()> {
    diary.append(&DiaryEvent::FeedbackResolved {
        request_id: request.request_id.clone(),
        turn_id: request.turn_id.clone(),
        decision: reply.decision,
        selected_items: reply.selected_items.clone(),
        created_at: now(),
    })?;
    Ok(())
}

/// 生成会话与轮次专属的卡片请求。
pub(crate) fn make_request(session_id: &str, turn_id: &str, card: AiCard) -> FeedbackRequest {
    FeedbackRequest {
        request_id: format!("feedback_{}", Ulid::new()),
        session_id: session_id.to_owned(),
        turn_id: turn_id.to_owned(),
        card,
    }
}

/// 提取应暂停批次的交互错误决议。
pub(crate) fn decision_for_error(code: ErrorCode) -> Option<FeedbackDecision> {
    match code {
        ErrorCode::Cancelled => Some(FeedbackDecision::Cancelled),
        ErrorCode::ApprovalDenied => Some(FeedbackDecision::Denied),
        ErrorCode::ApprovalTimeout => Some(FeedbackDecision::Timeout),
        _ => None,
    }
}

/// 记录没有单独卡片的批次停止决定。
pub(crate) fn record_batch_stop(
    diary: &mut SessionDiary,
    turn_id: &str,
    decision: FeedbackDecision,
) -> DmcResult<()> {
    let request_id = format!("batch_{}", Ulid::new());
    diary.append(&DiaryEvent::FeedbackRequested {
        request_id: request_id.clone(),
        turn_id: turn_id.to_owned(),
        card_kind: "batch_stop".into(),
        payload: Value::Null,
        created_at: now(),
    })?;
    diary.append(&DiaryEvent::FeedbackResolved {
        request_id,
        turn_id: turn_id.to_owned(),
        decision,
        selected_items: None,
        created_at: now(),
    })?;
    Ok(())
}

/// 广播保留兼容的日记事件。
pub(super) fn push_result(core: &AppCore, session_id: &str, event: &DiaryEvent) {
    if core.events().receiver_count() == 0 {
        return;
    }
    push_event(
        core,
        "ai.diary_event",
        json!({"session_id": session_id, "event": event}),
    );
}

/// 向统一频道发布已登记的工具调用或结果。
pub(super) fn push_stream_event(
    core: &AppCore,
    session_id: &str,
    event: &DiaryEvent,
    tool_name: &str,
) {
    use crate::{AiStreamDelta, AiStreamDeltaEvent};

    if core.events().receiver_count() == 0 {
        return;
    }
    // 供应商生成的调用标识可以包含任意文本。
    let safe_call_id = |id: &str| {
        core.redactor()
            .redact_for_exit(RedactionExit::ToolResult, id)
    };
    let (turn_id, delta) = match event {
        DiaryEvent::ToolCall {
            turn_id,
            call_id,
            call_index,
            ..
        } => (
            turn_id,
            AiStreamDelta::ToolCall {
                call_id: safe_call_id(call_id),
                call_index: *call_index,
                tool_name: tool_name.to_owned(),
            },
        ),
        DiaryEvent::ToolResult {
            turn_id,
            call_id,
            call_index,
            status,
            artifact_id,
            ..
        } => (
            turn_id,
            AiStreamDelta::ToolResult {
                tool_name: tool_name.to_owned(),
                call_id: safe_call_id(call_id),
                call_index: *call_index,
                status: *status,
                artifact_id: artifact_id.clone(),
            },
        ),
        _ => return,
    };
    AiStreamDeltaEvent::new(session_id, turn_id, delta).publish(core);
}

/// 通知订阅者一个工具任务已结束。
pub(super) fn push_settled(core: &AppCore, session_id: &str, turn_id: &str, call_index: usize) {
    if core.events().receiver_count() == 0 {
        return;
    }
    push_event(
        core,
        "ai.tool_settled",
        json!({
            "session_id": session_id, "turn_id": turn_id, "call_index": call_index,
        }),
    );
}

fn push_event(core: &AppCore, topic: &str, mut payload: Value) {
    if redact_value(core.redactor(), RedactionExit::ToolResult, &mut payload).is_ok() {
        core.events()
            .publish(dmc_core::DmcEventEnvelope::new(topic, payload));
    }
}

/// 将未批准的反馈转换为终止执行的错误。
pub(super) fn require_approval(decision: FeedbackDecision) -> DmcResult<()> {
    if decision == FeedbackDecision::Approved {
        Ok(())
    } else {
        Err(stopped_error(decision))
    }
}

/// 生成写入尚未执行时的结构化停止错误。
pub(super) fn stopped_error(decision: FeedbackDecision) -> DmcError {
    match decision {
        FeedbackDecision::Denied => DmcError::approval_denied("玩家拒绝本批次操作"),
        FeedbackDecision::Timeout => DmcError::approval_timeout("本批次审批等待超时"),
        FeedbackDecision::Interrupted
        | FeedbackDecision::Cancelled
        | FeedbackDecision::Approved => DmcError::cancelled("本批次已取消，工具尚未执行"),
    }
}

/// 将核心错误码映射为日记结账状态。
pub(super) fn error_status(code: ErrorCode) -> ToolResultStatus {
    match code {
        ErrorCode::Cancelled => ToolResultStatus::Cancelled,
        ErrorCode::ApprovalDenied => ToolResultStatus::ApprovalDenied,
        ErrorCode::ApprovalTimeout => ToolResultStatus::ApprovalTimeout,
        _ => ToolResultStatus::Error,
    }
}

/// 记录轮次级模型或运行时错误至会话日记并输出脱敏告警日志，防止刷新或超时后丢失排障依据。
pub(crate) fn record_turn_error(
    core: &AppCore,
    diary: &mut SessionDiary,
    session_id: &str,
    turn_id: &str,
    error: &DmcError,
) {
    let redactor = core.redactor();
    let message = redactor.redact_for_exit(RedactionExit::ToolResult, &error.message);
    let hint = error
        .hint
        .as_deref()
        .map(|h| redactor.redact_for_exit(RedactionExit::ToolResult, h));
    tracing::warn!(
        session_id = %session_id,
        turn_id = %turn_id,
        code = error.code.as_str(),
        message = %message,
        "AI 对话轮次执行失败"
    );
    let event = DiaryEvent::TurnError {
        turn_id: turn_id.to_owned(),
        code: error.code.as_str().to_owned(),
        message,
        hint,
        created_at: now(),
    };
    if diary.append(&event).is_ok() {
        push_result(core, session_id, &event);
    }
}

/// 超过外置阈值的工具结果落盘至会话产物目录并返回产物 ID（`artifact.read` 自身不二次外置）。
pub(super) async fn maybe_externalize(
    core: &AppCore,
    session_id: &str,
    name: &str,
    status: ToolResultStatus,
    content: &mut Value,
) -> Option<String> {
    if name == "artifact.read" {
        return None;
    }
    let inline = match content.as_str() {
        Some(text) => text.len() <= ARTIFACT_EXTERNALIZE_THRESHOLD_BYTES,
        None => evidence_io::fits(content, ARTIFACT_EXTERNALIZE_THRESHOLD_BYTES),
    };
    if inline {
        return None;
    }
    let err_code = content["error"]["code"].as_str().map(str::to_owned);
    let value = std::mem::take(content);
    match evidence_io::write(core, session_id, value, ArtifactFormat::ToolOutput).await {
        Ok(s) => {
            let mut out = json!({
                "artifact_id": s.artifact_id,
                "total_lines": s.total_lines,
                "preview_lines": s.preview_lines,
            });
            if let Some(code) = err_code {
                out["error"] = json!({"code": code});
            }
            *content = out;
            Some(s.artifact_id)
        }
        Err(_) => {
            *content = json!({
                "summary": "工具已结账，产物存储失败",
                "status": status,
                "error": err_code.map(|code| json!({"code": code})),
            });
            None
        }
    }
}
