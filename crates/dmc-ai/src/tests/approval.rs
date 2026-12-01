//! 验证执行器尚未轮询超时任务时，逾期批准也无法通过。

use super::*;

#[tokio::test]
async fn expired_pending_approval_returns_timeout_and_rejects_late_click() {
    let hub = DesktopApprovalHub::new(EventBus::default(), Arc::new(Redactor::with_home("")));
    let id = "expired";
    let (sender, receiver) = oneshot::channel();
    let event = DesktopL3ApprovalEvent {
        request_id: id.into(),
        channel: "desktop_ui".into(),
        command: "instance.delete".into(),
        origin_session_id: None,
        origin_turn_id: None,
        require_typed_confirmation: true,
        target_summary: "instance".into(),
        risk_summary: "test".into(),
        fixed_timeout_secs: 60,
    };
    hub.pending.lock().unwrap().insert(
        id.to_owned(),
        PendingL3Entry {
            sender,
            deadline: Instant::now() - Duration::from_secs(1),
            event,
        },
    );
    assert!(hub.pending_l3_approvals().is_empty());
    assert!(!hub.resolve_l3_approval(id, L3Decision::Approved).unwrap());
    assert_eq!(receiver.await.unwrap(), L3Decision::Timeout);
    assert_eq!(hub.pending_count(), 0);
}

#[tokio::test]
async fn approved_click_stays_approved_after_executor_deadline() {
    let redactor = Arc::new(Redactor::with_home(""));
    redactor.register("fixture", "private-id");
    let hub = DesktopApprovalHub::new(EventBus::default(), redactor);
    let mut request = std::pin::pin!(hub.request_approval(L3ApprovalRequest {
        channel: DispatchChannel::AiAgent,
        command: "instance.delete".into(),
        origin_session_id: Some("private-id-session".into()),
        origin_turn_id: Some("private-id-turn".into()),
        require_typed_confirmation: true,
        target_summary: "instance".into(),
        risk_summary: "test".into(),
        fixed_timeout_secs: 1,
    }));
    assert!(futures_util::poll!(&mut request).is_pending());
    let event = hub.pending_l3_approvals().pop().unwrap();
    assert_eq!(
        event.origin_session_id.as_deref(),
        Some("<REDACTED:fixture>-session")
    );
    assert_eq!(
        event.origin_turn_id.as_deref(),
        Some("<REDACTED:fixture>-turn")
    );
    assert!(event.require_typed_confirmation);
    let id = event.request_id;
    let deadline = hub.pending.lock().unwrap()[&id].deadline;
    assert!(hub.resolve_l3_approval(&id, L3Decision::Approved).unwrap());
    tokio::time::sleep_until(deadline).await;
    assert!(Instant::now() >= deadline);
    assert_eq!(request.await.unwrap(), L3Decision::Approved);
    assert_eq!(hub.pending_count(), 0);
}
