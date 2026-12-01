//! 转发桌面实时事件，广播溢出时补发仍有效的审批和能力快照。

use dmc_ai::{DesktopBridge, TOPIC_AI_FEEDBACK_REQUESTED, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED};
use dmc_core::{
    DmcEventEnvelope, EventBus, TAURI_EVENT_NAME, TOPIC_APP_CAPABILITIES, TOPIC_MC_LOG_BATCH,
    TOPIC_TASK_PROGRESS_BATCH,
};
use serde_json::json;
use std::sync::Arc;
use tauri::{AppHandle, Emitter};
use tokio::sync::broadcast::{
    error::{RecvError, TryRecvError},
    Receiver,
};
use tokio_util::sync::CancellationToken;

pub(super) fn main_event<R: tauri::Runtime>(
    app: &AppHandle<R>,
    topic: &str,
    payload: serde_json::Value,
) -> bool {
    if app
        .emit_to(
            tauri::EventTarget::webview_window("main"),
            TAURI_EVENT_NAME,
            DmcEventEnvelope::new(topic, payload),
        )
        .is_err()
    {
        tracing::warn!(topic, "向桌面主窗口发送事件失败");
        return false;
    }
    true
}

pub(super) fn spawn_event_forwarder<R: tauri::Runtime>(
    app: AppHandle<R>,
    bridge: DesktopBridge,
    receiver: Receiver<Arc<DmcEventEnvelope>>,
    shutdown: CancellationToken,
) {
    tauri::async_runtime::spawn(async move {
        forward_events(&bridge, receiver, &shutdown, |envelope| {
            if envelope.topic == dmc_core::TOPIC_CONFIG_CHANGED {
                let app_for_icon = app.clone();
                let core = bridge.core().clone();
                tauri::async_runtime::spawn(async move {
                    let ui = core.config_snapshot().await.ui;
                    crate::theme_icon::apply_from_ui(&app_for_icon, &ui);
                });
            }
            if app.emit(TAURI_EVENT_NAME, envelope).is_err() {
                tracing::warn!("向桌面窗口发送事件失败");
            }
        })
        .await;
    });
}

pub(super) async fn forward_events(
    bridge: &DesktopBridge,
    mut receiver: Receiver<Arc<DmcEventEnvelope>>,
    shutdown: &CancellationToken,
    mut emit: impl FnMut(&DmcEventEnvelope),
) {
    let mut dropped = 0_u64;
    loop {
        let received = tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            result = receiver.recv() => result,
        };
        match received {
            Ok(event) => emit_frame(event, &mut dropped, &mut emit),
            Err(RecvError::Closed) => return,
            Err(RecvError::Lagged(skipped)) => {
                let Some(skipped) =
                    drain_after_lag(&mut receiver, skipped, &mut dropped, shutdown, &mut emit)
                else {
                    return;
                };
                tracing::warn!(skipped, "桌面事件队列溢出，正在补发快照");
                emit_pending_approvals(bridge, &mut emit);
                let capabilities = tokio::select! {
                    biased;
                    () = shutdown.cancelled() => return,
                    caps = bridge.core().capabilities_snapshot() => caps,
                };
                let mut caps = json!(capabilities);
                // 即使后续没有预览帧，窗口也能据此得知状态流有缺口。
                caps["dropped_frames"] = json!(skipped);
                emit(&DmcEventEnvelope::new(TOPIC_APP_CAPABILITIES, caps));
            }
        }
    }
}

fn drain_after_lag(
    receiver: &mut Receiver<Arc<DmcEventEnvelope>>,
    mut skipped: u64,
    dropped: &mut u64,
    shutdown: &CancellationToken,
    emit: &mut impl FnMut(&DmcEventEnvelope),
) -> Option<u64> {
    *dropped = dropped.saturating_add(skipped);
    // 保序发送环中剩余的普通事件。审批统一从中心补发，以免重开已过期的卡片。
    for _ in 0..receiver.len().min(EventBus::DEFAULT_CAPACITY) {
        if shutdown.is_cancelled() {
            return None;
        }
        match receiver.try_recv() {
            Ok(event)
                if matches!(
                    event.topic.as_str(),
                    TOPIC_DESKTOP_L3_APPROVAL_REQUESTED | TOPIC_AI_FEEDBACK_REQUESTED
                ) => {}
            Ok(event) => emit_frame(event, dropped, emit),
            Err(TryRecvError::Lagged(count)) => {
                skipped = skipped.saturating_add(count);
                *dropped = dropped.saturating_add(count);
            }
            Err(TryRecvError::Empty | TryRecvError::Closed) => break,
        }
    }
    Some(skipped)
}

fn emit_pending_approvals(bridge: &DesktopBridge, emit: &mut impl FnMut(&DmcEventEnvelope)) {
    for event in bridge.pending_l3_approvals() {
        emit(&DmcEventEnvelope::new(
            TOPIC_DESKTOP_L3_APPROVAL_REQUESTED,
            json!(event),
        ));
    }
    for event in bridge.pending_ai_feedbacks() {
        emit(&DmcEventEnvelope::new(
            TOPIC_AI_FEEDBACK_REQUESTED,
            json!(event),
        ));
    }
}

fn emit_frame(
    event: Arc<DmcEventEnvelope>,
    dropped: &mut u64,
    emit: &mut impl FnMut(&DmcEventEnvelope),
) {
    if *dropped > 0
        && matches!(
            event.topic.as_str(),
            TOPIC_MC_LOG_BATCH | TOPIC_TASK_PROGRESS_BATCH
        )
    {
        let mut owned = Arc::unwrap_or_clone(event);
        if let Some(payload) = owned.payload.as_object_mut() {
            let previous = payload
                .get("dropped_frames")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            payload.insert(
                "dropped_frames".into(),
                json!(previous.saturating_add(std::mem::take(dropped))),
            );
        }
        emit(&owned);
        return;
    }
    emit(&event);
}
