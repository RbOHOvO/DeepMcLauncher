use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::types::RunState;

/// Outer Tauri v2 event name (`dmc:event` avoids dots disallowed by Tauri v2).
pub const TAURI_EVENT_NAME: &str = "dmc:event";

pub const TOPIC_TASK_PROGRESS_BATCH: &str = "task.progress_batch";
pub const TOPIC_MC_LOG_BATCH: &str = "mc.log_batch";
pub const TOPIC_MC_PROCESS_STATE: &str = "mc.process_state";
pub const TOPIC_AI_STREAM_DELTA: &str = "ai.stream_delta";
pub const TOPIC_APP_CAPABILITIES: &str = "app.capabilities";

/// Unified event envelope emitted via Tauri `app.emit("dmc:event", ...)` and `/v1/events` SSE.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DmcEventEnvelope {
    pub topic: String,
    pub payload: serde_json::Value,
}

impl DmcEventEnvelope {
    pub fn new(topic: impl Into<String>, payload: serde_json::Value) -> Self {
        Self {
            topic: topic.into(),
            payload,
        }
    }

    pub fn from_typed<T: Serialize>(
        topic: impl Into<String>,
        payload: &T,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            topic: topic.into(),
            payload: serde_json::to_value(payload)?,
        })
    }
}

/// Progress snapshot for a single active download or install task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskProgressItem {
    pub task_id: String,
    pub label: String,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub completed_files: usize,
    pub total_files: usize,
    pub status: String,
}

/// Aggregated download/task progress pushed at most once every 100ms (`task.progress_batch`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskProgressBatch {
    pub tasks: Vec<TaskProgressItem>,
    #[serde(default)]
    pub dropped_frames: u64,
}

/// Redacted Minecraft game log lines batched every 50ms (`mc.log_batch`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McLogBatch {
    pub run_id: String,
    pub seq: u64,
    #[serde(default)]
    pub dropped_frames: u64,
    pub lines: Vec<String>,
}

/// Lifecycle transition event for a managed Minecraft JVM process (`mc.process_state`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McProcessStateEvent {
    pub run_id: String,
    pub instance_id: String,
    pub state: RunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Lightweight UI slot descriptor pushed to the React frontend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiSlotItem {
    pub slot: String,
    pub widget_id: String,
    pub order: i32,
}

/// Feature flags & UI slot capability snapshot (`app.capabilities`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppCapabilitiesEvent {
    pub features: BTreeMap<String, bool>,
    pub ui_slots: Vec<UiSlotItem>,
}

/// In-process broadcast bus feeding Tauri `dmc:event` and local HTTP `/v1/events` SSE clients.
#[derive(Debug, Clone)]
pub struct EventBus {
    tx: broadcast::Sender<DmcEventEnvelope>,
}

impl EventBus {
    pub const DEFAULT_CAPACITY: usize = 1024;

    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity.max(16));
        Self { tx }
    }

    pub fn publish(&self, event: DmcEventEnvelope) {
        let _ = self.tx.send(event);
    }

    pub fn publish_typed<T: Serialize>(&self, topic: impl Into<String>, payload: &T) {
        if let Ok(envelope) = DmcEventEnvelope::from_typed(topic, payload) {
            self.publish(envelope);
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DmcEventEnvelope> {
        self.tx.subscribe()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CAPACITY)
    }
}
