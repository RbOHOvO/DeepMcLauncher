//! 确认卡在派发前登记，并在未执行项结账前记录实际决议。

use std::time::Duration;

use dmc_core::security::RedactionExit;
use dmc_core::{AppCore, DmcError, DmcResult, ErrorCode};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use crate::cards::{AiCard, FeedbackChannel, FeedbackReply, FeedbackRequest};
use crate::diary::{
    now, redact_value, DiaryEvent, FeedbackDecision, SessionDiary, ToolResultStatus,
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
    redact_value(core.redactor(), RedactionExit::ToolResult, &mut payload)?;
    request.card = serde_json::from_value(payload.clone())?;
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
        core.events().publish_typed(topic, &payload);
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
