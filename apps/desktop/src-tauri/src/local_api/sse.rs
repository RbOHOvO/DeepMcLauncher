//! 为本机 CLI 筛选事件，慢订阅者按有界队列合并预览帧。

use super::{failure, LocalApiState};
use axum::body::{Body, Bytes};
use axum::extract::{rejection::QueryRejection, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use dmc_core::{
    DmcError, DmcEventEnvelope, EventBus, TOPIC_MC_LOG_BATCH, TOPIC_TASK_PROGRESS_BATCH,
};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::broadcast::{
    error::{RecvError, TryRecvError},
    Receiver,
};
use tokio::time::{timeout_at, Duration, Instant};
use tokio_util::sync::CancellationToken;

const KEEP_ALIVE: Duration = Duration::from_secs(15);

#[derive(Serialize)]
struct DroppedEventFrame<'a> {
    topic: &'a str,
    payload: &'a Value,
    dropped_frames: u64,
}

#[derive(Default, Deserialize)]
pub(super) struct EventQuery {
    topics: Option<String>,
}

pub(super) async fn events(
    State(state): State<LocalApiState>,
    query: Result<Query<EventQuery>, QueryRejection>,
) -> Response {
    let Query(query) = match query {
        Ok(query) => query,
        Err(_) => {
            return failure(
                StatusCode::BAD_REQUEST,
                DmcError::invalid_params("事件频道参数无效。"),
            )
        }
    };
    let topics: BTreeSet<_> = query
        .topics
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|topic| !topic.is_empty())
        .map(str::to_owned)
        .collect();
    let frames = EventFrames {
        rx: state.dispatcher.core().events().subscribe(),
        shutdown: state.shutdown,
        topics,
        pending: VecDeque::new(),
        dropped: 0,
    };
    let body = stream::unfold(
        (frames, Instant::now() + KEEP_ALIVE),
        |(mut frames, deadline)| async move {
            let bytes = frames.next_before(deadline).await?;
            Some((
                Ok::<_, Infallible>(bytes),
                (frames, Instant::now() + KEEP_ALIVE),
            ))
        },
    );
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        Body::from_stream(body),
    )
        .into_response()
}

struct EventFrames {
    rx: Receiver<Arc<DmcEventEnvelope>>,
    shutdown: CancellationToken,
    topics: BTreeSet<String>,
    pending: VecDeque<Arc<DmcEventEnvelope>>,
    dropped: u64,
}

impl EventFrames {
    async fn next_before(&mut self, deadline: Instant) -> Option<Bytes> {
        match timeout_at(deadline, self.next()).await {
            Ok(frame) => frame,
            Err(_) => Some(Bytes::from_static(b":\n\n")),
        }
    }

    async fn next(&mut self) -> Option<Bytes> {
        loop {
            if self.shutdown.is_cancelled() {
                return None;
            }
            if let Some(event) = self.pending.pop_front() {
                return Some(self.encode(&event));
            }
            let received = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => return None,
                res = self.rx.recv() => res,
            };
            match received {
                Ok(event) if self.matches(&event) => return Some(self.encode(&event)),
                Ok(_) => {}
                Err(RecvError::Lagged(skipped)) => {
                    self.dropped = self.dropped.saturating_add(skipped);
                    self.catch_up();
                }
                Err(RecvError::Closed) => return None,
            }
        }
    }

    fn encode(&mut self, event: &DmcEventEnvelope) -> Bytes {
        // Compact JSON escapes CR/LF inside every string, including topic names and object keys.
        // Serialize directly into the wire frame so the HTTP body can take ownership of it.
        let mut frame = Vec::with_capacity(256);
        frame.extend_from_slice(b"data: ");
        let encoded = if self.dropped == 0 {
            serde_json::to_writer(&mut frame, event)
        } else {
            let DmcEventEnvelope { topic, payload } = event;
            serde_json::to_writer(
                &mut frame,
                &DroppedEventFrame {
                    topic,
                    payload,
                    dropped_frames: std::mem::take(&mut self.dropped),
                },
            )
        };
        if encoded.is_err() {
            return Bytes::from_static(b"data: {}\n\n");
        }
        frame.extend_from_slice(b"\n\n");
        Bytes::from(frame)
    }

    fn matches(&self, event: &DmcEventEnvelope) -> bool {
        self.topics.is_empty() || self.topics.contains(&event.topic)
    }

    fn catch_up(&mut self) {
        // 有界追赶，仅合并日志、进度预览，保留下一条状态等普通事件。
        for _ in 0..self.rx.len().min(EventBus::DEFAULT_CAPACITY) {
            match self.rx.try_recv() {
                Ok(event) if self.matches(&event) => {
                    let preview = matches!(
                        event.topic.as_str(),
                        TOPIC_MC_LOG_BATCH | TOPIC_TASK_PROGRESS_BATCH
                    );
                    if preview {
                        if let Some(index) =
                            self.pending.iter().position(|old| old.topic == event.topic)
                        {
                            self.pending.remove(index);
                            self.dropped = self.dropped.saturating_add(1);
                        }
                    }
                    self.pending.push_back(event);
                    if !preview {
                        break;
                    }
                }
                Ok(_) => {}
                Err(TryRecvError::Lagged(skipped)) => {
                    self.dropped = self.dropped.saturating_add(skipped)
                }
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn idle_heartbeat_and_json_frame_boundaries() {
        let (tx, rx) = tokio::sync::broadcast::channel(1);
        let mut frames = EventFrames {
            rx,
            shutdown: CancellationToken::new(),
            topics: BTreeSet::new(),
            pending: VecDeque::new(),
            dropped: 0,
        };
        assert_eq!(frames.next_before(Instant::now()).await.unwrap(), ":\n\n");
        let event = DmcEventEnvelope::new(
            TOPIC_MC_LOG_BATCH,
            serde_json::json!({"lines": ["first\r\n\ndata: next", "末行"]}),
        );
        let expected = format!("data: {}\n\n", serde_json::to_string(&event).unwrap());
        tx.send(Arc::new(event)).unwrap();
        assert_eq!(
            frames.next_before(Instant::now()).await.unwrap().as_ref(),
            expected.as_bytes()
        );
        drop(tx);
        assert!(frames.next_before(Instant::now()).await.is_none());
    }
}
