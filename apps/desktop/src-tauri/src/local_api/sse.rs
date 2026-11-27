//! 为本机 CLI 筛选事件，慢订阅者按有界队列合并预览帧。

use super::{failure, LocalApiState};
use axum::extract::{rejection::QueryRejection, Query, State};
use axum::http::StatusCode;
use axum::response::{
    sse::{Event, KeepAlive, Sse},
    IntoResponse, Response,
};
use dmc_core::{
    DmcError, DmcEventEnvelope, EventBus, TOPIC_MC_LOG_BATCH, TOPIC_TASK_PROGRESS_BATCH,
};
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeSet, VecDeque};
use std::convert::Infallible;
use tokio::sync::broadcast::{
    error::{RecvError, TryRecvError},
    Receiver,
};
use tokio_util::sync::CancellationToken;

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
    let frames = stream::unfold(
        EventFrames {
            rx: state.dispatcher.core().events().subscribe(),
            shutdown: state.shutdown,
            topics,
            pending: VecDeque::new(),
            dropped: 0,
        },
        |mut frames| async move {
            let frame = frames.next().await?;
            Some((Ok::<_, Infallible>(frame), frames))
        },
    );
    Sse::new(frames)
        .keep_alive(KeepAlive::default())
        .into_response()
}

struct EventFrames {
    rx: Receiver<DmcEventEnvelope>,
    shutdown: CancellationToken,
    topics: BTreeSet<String>,
    pending: VecDeque<DmcEventEnvelope>,
    dropped: u64,
}

impl EventFrames {
    async fn next(&mut self) -> Option<Event> {
        loop {
            if self.shutdown.is_cancelled() {
                return None;
            }
            if let Some(event) = self.pending.pop_front() {
                let mut frame = json!(event);
                if self.dropped > 0 {
                    frame["dropped_frames"] = json!(std::mem::take(&mut self.dropped));
                }
                return Some(Event::default().data(frame.to_string()));
            }
            let received = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => return None,
                res = self.rx.recv() => res,
            };
            match received {
                Ok(event) if self.matches(&event) => self.pending.push_back(event),
                Ok(_) => {}
                Err(RecvError::Lagged(skipped)) => {
                    self.dropped = self.dropped.saturating_add(skipped);
                    self.catch_up();
                }
                Err(RecvError::Closed) => return None,
            }
        }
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
