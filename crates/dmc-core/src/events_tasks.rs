//! Keep live task progress available between subscriptions and remove tasks when their owner exits.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use ulid::Ulid;

use super::{EventBus, TaskProgressBatch, TaskProgressItem, TOPIC_TASK_PROGRESS_BATCH};

pub(super) type TaskMap = Arc<Mutex<BTreeMap<Ulid, TaskProgressItem>>>;

pub(crate) struct ActiveTask {
    bus: EventBus,
    key: Ulid,
}

impl EventBus {
    pub(crate) fn track_task(&self, initial: TaskProgressItem) -> Arc<ActiveTask> {
        let key = Ulid::new();
        self.active_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, initial);
        Arc::new(ActiveTask {
            bus: self.clone(),
            key,
        })
    }

    /// Snapshot in-flight progress even when no GUI or SSE client was listening.
    pub fn active_tasks(&self) -> Vec<TaskProgressItem> {
        self.active_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }
}

impl ActiveTask {
    pub(crate) fn publish(&self, frame: TaskProgressItem) {
        let mut tasks = self
            .bus
            .active_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if frame.status == "running" {
            if let Some(task) = tasks.get_mut(&self.key) {
                task.clone_from(&frame);
            }
        } else {
            tasks.remove(&self.key);
        }
        drop(tasks);
        self.bus.publish_typed(
            TOPIC_TASK_PROGRESS_BATCH,
            &TaskProgressBatch {
                tasks: vec![frame],
                dropped_frames: 0,
            },
        );
    }
}

impl Drop for ActiveTask {
    fn drop(&mut self) {
        self.bus
            .active_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}
