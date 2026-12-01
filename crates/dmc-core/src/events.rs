//! 进程内高频事件广播总线（In-process broadcast `EventBus` & typed envelopes）。
//!
//! 对接 Tauri `dmc:event` 与本机 `/v1/events` SSE；无活跃订阅者时跳过 JSON 序列化实现零分配快路径。

use std::collections::BTreeMap;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::types::RunState;
#[path = "events_tasks.rs"]
mod tasks;
pub(crate) use tasks::ActiveTask;

/// Tauri v2 外层统一事件名（`dmc:event` 规避 Tauri v2 禁止事件名带点号 `.` 的限制）。
pub const TAURI_EVENT_NAME: &str = "dmc:event";

/// 下载与安装任务进度聚合频道（至多每 100ms 推送一帧）。
pub const TOPIC_TASK_PROGRESS_BATCH: &str = "task.progress_batch";
/// Minecraft 游戏运行日志批推送频道（每 50ms 打包脱敏推送）。
pub const TOPIC_MC_LOG_BATCH: &str = "mc.log_batch";
/// 受管游戏进程状态跃迁频道（启动中、运行中、已退出/崩溃）。
pub const TOPIC_MC_PROCESS_STATE: &str = "mc.process_state";
/// 正式实例的 Minecraft 启动阶段频道。
pub const TOPIC_MC_LAUNCH_STAGE: &str = "mc.launch_stage";
/// 内置 AI 工作台流式输出增量频道（思考链、正文与卡片）。
pub const TOPIC_AI_STREAM_DELTA: &str = "ai.stream_delta";
/// 功能开关与前端 UI Slot 能力快照广播频道。
pub const TOPIC_APP_CAPABILITIES: &str = "app.capabilities";

/// Signals that clients should reload their instance inventory.
pub const TOPIC_INVENTORY_CHANGED: &str = "instance.inventory_changed";
/// Signals that clients should reload their committed global configuration.
pub const TOPIC_CONFIG_CHANGED: &str = "config.changed";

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_id: Option<String>,
    pub run_id: String,
    pub seq: u64,
    #[serde(default)]
    pub dropped_frames: u64,
    pub lines: Vec<String>,
}

/// 受管 Minecraft JVM 进程生命周期变更事件（对应 `mc.process_state`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McProcessStateEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    pub run_id: String,
    pub instance_id: String,
    pub state: RunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// 正式实例启动过程中实际进入的阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LaunchStage {
    Auth,
    Java,
    VerifyFiles,
    Natives,
    Spawn,
    Loading,
    WindowReady,
    Failed,
}

/// 正式实例启动进度（对应 `mc.launch_stage`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McLaunchStageEvent {
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub stage: LaunchStage,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
    pub progress: u8,
    pub label_zh: String,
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

/// 进程内多订阅广播总线，向 Tauri `dmc:event` 与本机 HTTP `/v1/events` SSE 扇出共享 `Arc` 事件。
#[derive(Debug, Clone)]
pub struct EventBus {
    active_tasks: tasks::TaskMap,
    tx: broadcast::Sender<Arc<DmcEventEnvelope>>,
}

impl EventBus {
    /// 默认广播环形缓冲容量（可吸收短时高频日志/进度突发）。
    pub const DEFAULT_CAPACITY: usize = 1024;

    /// 按指定容量创建事件总线（最小兜底容量为 `16`）。
    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity.max(16));
        Self {
            tx,
            active_tasks: Default::default(),
        }
    }

    /// 返回当前活跃订阅者数量（用于判断是否启用零分配快路径）。
    pub fn receiver_count(&self) -> usize {
        self.tx.receiver_count()
    }

    /// 发布启动阶段的固定进度和文案，事件仅包含标识符和阶段元数据。
    pub(crate) fn publish_launch_stage(
        &self,
        instance_id: &str,
        run_id: Option<&str>,
        stage: LaunchStage,
    ) {
        if self.receiver_count() == 0 {
            return;
        }
        let (progress, label_zh) = match stage {
            LaunchStage::Auth => (15, "正在核验账号凭据…"),
            LaunchStage::Java => (30, "正在匹配 Java 运行时…"),
            LaunchStage::VerifyFiles => (48, "正在校验核心与依赖文件…"),
            LaunchStage::Natives => (68, "正在准备原生库…"),
            LaunchStage::Spawn => (82, "正在拉起游戏进程…"),
            LaunchStage::Loading => (90, "游戏初始化中，等待窗口就绪…"),
            LaunchStage::Failed => (100, "启动未完成"),
            LaunchStage::WindowReady => (100, "游戏窗口已就绪"),
        };
        self.publish_typed(
            TOPIC_MC_LAUNCH_STAGE,
            &McLaunchStageEvent {
                instance_id: instance_id.to_owned(),
                run_id: run_id.map(str::to_owned),
                stage,
                failed: stage == LaunchStage::Failed,
                progress,
                label_zh: label_zh.into(),
            },
        );
    }

    /// 发布已构造好的事件信封；无订阅者时直接返回避免无效入队。
    pub fn publish(&self, event: DmcEventEnvelope) {
        // 0 订阅快路径：无 GUI/SSE 监听时直接短路，避免高频推送产生无效广播开销。
        if self.tx.receiver_count() == 0 {
            return;
        }
        let _ = self.tx.send(Arc::new(event));
    }

    /// 直接发布预封装的共享事件信封，供多订阅者零深拷贝扇出。
    pub fn publish_arc(&self, event: Arc<DmcEventEnvelope>) {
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
            let _ = self.tx.send(Arc::new(envelope));
        }
    }

    /// 订阅后续广播事件（每个订阅者拥有独立游标且共享同一份 `Arc<DmcEventEnvelope>`，过滤频道前零深拷贝）。
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<DmcEventEnvelope>> {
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
