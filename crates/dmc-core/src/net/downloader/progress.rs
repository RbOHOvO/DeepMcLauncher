//! 下载进度无锁原子汇总与 100ms 节流广播器（`task.progress_batch`，落实 `INV-08`）。
//!
//! 并发下载成百上千个资源对象时，各协程仅通过 `Relaxed` 原子操作累加字节与文件计数，由独立后台定时器每 100ms
//! 采样一次瞬时速率并向 `EventBus` 发送单帧汇总快照，避免逐 chunk 推送事件阻塞 IPC 与 UI 主线程。

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::events::{ActiveTask, TaskProgressItem};

/// Lock-free atomic progress counters shared across concurrent workers of a single batch.
pub(crate) struct SharedBatchMetrics {
    pub(crate) task_id: String,
    pub(crate) label: String,
    pub(crate) instance_id: Option<String>,
    pub(crate) call_id: Option<String>,
    pub(crate) total_files: usize,
    pub(crate) completed_files: AtomicUsize,
    pub(crate) skipped_existing: AtomicUsize,
    pub(crate) fallback_to_official_count: AtomicUsize,
    pub(crate) completed_bytes: AtomicU64,
    pub(crate) total_bytes: AtomicU64,
}

impl SharedBatchMetrics {
    pub(crate) fn new(
        task_id: String,
        label: String,
        instance_id: Option<String>,
        call_id: Option<String>,
        total_files: usize,
        initial_total: u64,
    ) -> Self {
        Self {
            task_id,
            label,
            instance_id,
            call_id,
            total_files,
            completed_files: AtomicUsize::new(0),
            skipped_existing: AtomicUsize::new(0),
            fallback_to_official_count: AtomicUsize::new(0),
            completed_bytes: AtomicU64::new(0),
            total_bytes: AtomicU64::new(initial_total),
        }
    }

    /// 未知大小的文件只贡献当前镜像的估算值。源切换或 416 丢弃检查点时，
    /// 以差额修正整批总数，避免把两个镜像对同一文件的长度累加。
    pub(crate) fn update_inferred_total(&self, previous: &mut u64, size: u64) {
        match size.cmp(previous) {
            std::cmp::Ordering::Greater => self
                .total_bytes
                .fetch_add(size - *previous, Ordering::Relaxed),
            std::cmp::Ordering::Less => self
                .total_bytes
                .fetch_sub(*previous - size, Ordering::Relaxed),
            std::cmp::Ordering::Equal => return,
        };
        *previous = size;
    }

    pub(crate) fn add_completed_bytes(&self, delta: u64) {
        if delta > 0 {
            self.completed_bytes.fetch_add(delta, Ordering::Relaxed);
        }
    }

    pub(crate) fn sub_completed_bytes(&self, delta: u64) {
        if delta == 0 {
            return;
        }
        let mut cur = self.completed_bytes.load(Ordering::Relaxed);
        loop {
            let next = cur.saturating_sub(delta);
            match self.completed_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    pub(crate) fn snapshot_item(&self, speed_bps: u64, status: &str) -> TaskProgressItem {
        let completed = self.completed_bytes.load(Ordering::Relaxed);
        let total = self.total_bytes.load(Ordering::Relaxed).max(completed);
        TaskProgressItem {
            task_id: self.task_id.clone(),
            label: self.label.clone(),
            instance_id: self.instance_id.clone(),
            call_id: self.call_id.clone(),
            completed_bytes: completed,
            total_bytes: total,
            speed_bytes_per_sec: speed_bps,
            completed_files: self.completed_files.load(Ordering::Relaxed),
            total_files: self.total_files,
            status: status.to_string(),
        }
    }
}

/// 启动后台 100ms 周期定时器，持续向 `EventBus` 发布汇总后的 `TaskProgressBatch` 进度帧。
pub(crate) fn spawn_progress_ticker(
    task: Option<std::sync::Weak<ActiveTask>>,
    interval: Duration,
    metrics: Arc<SharedBatchMetrics>,
    stop: CancellationToken,
) -> Option<tokio::task::JoinHandle<()>> {
    let task = task?;
    let interval_dur = interval.max(Duration::from_millis(10));

    Some(tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval_at(tokio::time::Instant::now() + interval_dur, interval_dur);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut prev_bytes = metrics.completed_bytes.load(Ordering::Relaxed);
        let mut prev_at = Instant::now();

        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = ticker.tick() => {
                    let now = Instant::now();
                    let cur_bytes = metrics.completed_bytes.load(Ordering::Relaxed);
                    let dt_secs = now.duration_since(prev_at).as_secs_f64();
                    let speed_bps = if dt_secs > 0.0 {
                        ((cur_bytes.saturating_sub(prev_bytes)) as f64 / dt_secs) as u64
                    } else {
                        0
                    };
                    prev_bytes = cur_bytes;
                    prev_at = now;

                    let Some(task) = task.upgrade() else { break };
                    task.publish(metrics.snapshot_item(speed_bps, "running"));
                }
            }
        }
    }))
}

/// 向 `EventBus` 发送单帧终态或关键节点（如 `completed`、`cancelled`、`PAUSED_NO_MIRROR`）的 `TaskProgressBatch`。
pub(crate) fn publish_progress_frame(
    task: Option<&ActiveTask>,
    metrics: &SharedBatchMetrics,
    speed_bps: u64,
    status: &str,
) {
    if let Some(task) = task {
        task.publish(metrics.snapshot_item(speed_bps, status));
    }
}
