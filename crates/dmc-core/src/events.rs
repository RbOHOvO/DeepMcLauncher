//! 进程内高频事件广播总线（In-process broadcast `EventBus` & typed envelopes）。
//!
//! 对接 Tauri `dmc:event` 与本机 `/v1/events` SSE；无活跃订阅者时跳过 JSON 序列化实现零分配快路径。

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::types::RunState;

/// Tauri v2 外层统一事件名（`dmc:event` 规避 Tauri v2 禁止事件名带点号 `.` 的限制）。
pub const TAURI_EVENT_NAME: &str = "dmc:event";

/// 下载与安装任务进度聚合频道（至多每 100ms 推送一帧）。
pub const TOPIC_TASK_PROGRESS_BATCH: &str = "task.progress_batch";
/// Minecraft 游戏运行日志批推送频道（每 50ms 打包脱敏推送）。
pub const TOPIC_MC_LOG_BATCH: &str = "mc.log_batch";
/// 受管游戏进程状态跃迁频道（启动中、运行中、已退出/崩溃）。
pub const TOPIC_MC_PROCESS_STATE: &str = "mc.process_state";
/// 内置 AI 工作台流式输出增量频道（思考链、正文与卡片）。
pub const TOPIC_AI_STREAM_DELTA: &str = "ai.stream_delta";
/// 功能开关与前端 UI Slot 能力快照广播频道。
pub const TOPIC_APP_CAPABILITIES: &str = "app.capabilities";

/// 统一事件信封，供 Tauri `app.emit("dmc:event", ...)` 与本机 `/v1/events` SSE 共用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DmcEventEnvelope {
    /// 逻辑事件频道名（如 `mc.log_batch`、`task.progress_batch`）。
    pub topic: String,
    /// 已脱敏的事件载荷 JSON。
    pub payload: serde_json::Value,
}

impl DmcEventEnvelope {
    /// 使用原始 JSON 载荷直接构造事件信封。
    pub fn new(topic: impl Into<String>, payload: serde_json::Value) -> Self {
        Self {
            topic: topic.into(),
            payload,
        }
    }

    /// 将强类型事件载荷序列化为统一事件信封。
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

/// 单个活跃下载或安装任务的实时进度快照。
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

/// 100ms 节流聚合后的批量任务进度帧（对应 `task.progress_batch`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskProgressBatch {
    pub tasks: Vec<TaskProgressItem>,
    #[serde(default)]
    pub dropped_frames: u64,
}

/// 50ms 批打包的已脱敏 Minecraft 日志帧（对应 `mc.log_batch`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McLogBatch {
    pub run_id: String,
    pub seq: u64,
    #[serde(default)]
    pub dropped_frames: u64,
    pub lines: Vec<String>,
}

/// 受管 Minecraft JVM 进程生命周期变更事件（对应 `mc.process_state`）。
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

/// 推送给 React 前端的轻量 UI 插槽描述项（按 `order` 排序渲染）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiSlotItem {
    pub slot: String,
    pub widget_id: String,
    pub order: i32,
}

/// 功能开关状态与前端 UI Slot 能力快照（对应 `app.capabilities`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppCapabilitiesEvent {
    pub features: BTreeMap<String, bool>,
    pub ui_slots: Vec<UiSlotItem>,
}

/// 进程内多订阅广播总线，向 Tauri `dmc:event` 与本机 HTTP `/v1/events` SSE 扇出事件。
#[derive(Debug, Clone)]
pub struct EventBus {
    tx: broadcast::Sender<DmcEventEnvelope>,
}

impl EventBus {
    /// 默认广播环形缓冲容量（可吸收短时高频日志/进度突发）。
    pub const DEFAULT_CAPACITY: usize = 1024;

    /// 按指定容量创建事件总线（最小兜底容量为 `16`）。
    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity.max(16));
        Self { tx }
    }

    /// 返回当前活跃订阅者数量（用于判断是否启用零分配快路径）。
    pub fn receiver_count(&self) -> usize {
        self.tx.receiver_count()
    }

    /// 发布已构造好的事件信封；无订阅者时直接返回避免无效入队。
    pub fn publish(&self, event: DmcEventEnvelope) {
        // 0 订阅快路径：无 GUI/SSE 监听时直接短路，避免高频推送产生无效广播开销。
        if self.tx.receiver_count() == 0 {
            return;
        }
        let _ = self.tx.send(event);
    }

    /// 发布强类型事件载荷；无订阅者时在序列化之前短路，实现零堆分配。
    pub fn publish_typed<T: Serialize>(&self, topic: impl Into<String>, payload: &T) {
        // 0 订阅零分配短路：在 `serde_json::to_value` 之前提前退出，避免无监听场景白白序列化高频日志与进度。
        if self.tx.receiver_count() == 0 {
            return;
        }
        if let Ok(envelope) = DmcEventEnvelope::from_typed(topic, payload) {
            let _ = self.tx.send(envelope);
        }
    }

    /// 订阅后续广播事件（每个订阅者拥有独立游标，互不阻塞）。
    pub fn subscribe(&self) -> broadcast::Receiver<DmcEventEnvelope> {
        self.tx.subscribe()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CAPACITY)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use serde::Serializer;

    use super::*;

    struct CountingPayload {
        calls: Arc<AtomicUsize>,
    }

    impl Serialize for CountingPayload {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            serializer.serialize_str("counted")
        }
    }

    #[tokio::test]
    async fn publish_typed_skips_serialization_when_no_subscribers_exist() {
        let bus = EventBus::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let payload = CountingPayload {
            calls: Arc::clone(&calls),
        };

        assert_eq!(bus.receiver_count(), 0);
        bus.publish_typed(TOPIC_MC_LOG_BATCH, &payload);
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let mut rx = bus.subscribe();
        assert_eq!(bus.receiver_count(), 1);
        bus.publish_typed(TOPIC_MC_LOG_BATCH, &payload);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let received = rx.recv().await.expect("receive published event");
        assert_eq!(
            received.payload,
            serde_json::Value::String("counted".into())
        );

        drop(rx);
        assert_eq!(bus.receiver_count(), 0);
        bus.publish_typed(TOPIC_MC_LOG_BATCH, &payload);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
