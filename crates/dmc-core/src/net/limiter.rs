//! 全局下载带宽限速器（异步 GCRA 虚拟调度算法，含纪元号 `epoch` 与 `Drop` 自动退账守卫）。
//!
//! 当玩家未限速时走 `AtomicU64 == 0` 无锁零开销快路径；开启限速时多下载协程共享同一个理论到达时间 `tat`
//! 按序排队放行，既避免所有协程同时睡醒造成瞬时突发超速，又保证取消或切源时不会留下“幽灵欠账”。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};

#[derive(Debug)]
struct LimiterState {
    tat: Instant,
    epoch: u64,
}

/// 预扣带宽配额的 RAII 守卫：当 `acquire` Future 因取消或外层 `tokio::select!`（如热关 BMCLAPI）被提前丢弃时，
/// 自动把尚未睡完的等待时长退回 `tat`，防止后续协程白等不存在的“幽灵配额”。
struct ReservationDropGuard<'a> {
    state: &'a Mutex<LimiterState>,
    reserved_epoch: u64,
    deadline: Instant,
    increment: Duration,
    completed: bool,
}

impl Drop for ReservationDropGuard<'_> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let unspent = self
            .deadline
            .saturating_duration_since(Instant::now())
            .min(self.increment);
        if unspent > Duration::ZERO {
            if let Ok(mut st) = self.state.lock() {
                // 仅当限速纪元未变时才退回 `tat`；若中途调过 `set_limit_bytes_per_sec` 重置了 `tat`，
                // 旧纪元的退账必须忽略，否则会把新纪元的 `tat` 误减到过去造成瞬时超速。
                if st.epoch == self.reserved_epoch {
                    if let Some(adjusted) = st.tat.checked_sub(unspent) {
                        st.tat = adjusted;
                    }
                }
            }
        }
    }
}

/// 跨全部下载并发协程共享的全局带宽限速器。
#[derive(Debug)]
pub struct BandwidthLimiter {
    rate_bytes_per_sec: AtomicU64,
    state: Mutex<LimiterState>,
}

impl Default for BandwidthLimiter {
    fn default() -> Self {
        Self::new(None)
    }
}

impl BandwidthLimiter {
    /// 创建全局带宽限速器；传入 `None` 或 `Some(0)` 表示不限速。
    pub fn new(limit_bytes_per_sec: Option<u64>) -> Self {
        let rate = limit_bytes_per_sec.unwrap_or(0);
        Self {
            rate_bytes_per_sec: AtomicU64::new(rate),
            state: Mutex::new(LimiterState {
                tat: Instant::now(),
                epoch: 0,
            }),
        }
    }

    /// 运行时动态修改或关闭（`None` / `Some(0)`）全局下载限速，并递增 `epoch` 隔离旧速率下的在途睡眠协程。
    pub fn set_limit_bytes_per_sec(&self, limit_bytes_per_sec: Option<u64>) {
        let next_rate = limit_bytes_per_sec.unwrap_or(0);
        let prev_rate = self.rate_bytes_per_sec.swap(next_rate, Ordering::Relaxed);
        if prev_rate != next_rate {
            if let Ok(mut st) = self.state.lock() {
                st.tat = Instant::now();
                st.epoch = st.epoch.wrapping_add(1);
            }
        }
    }

    /// 返回当前生效的全局每秒字节限速值；未限速时返回 `None`。
    pub fn limit_bytes_per_sec(&self) -> Option<u64> {
        let rate = self.rate_bytes_per_sec.load(Ordering::Relaxed);
        (rate > 0).then_some(rate)
    }

    fn burst_capacity(rate: u64) -> f64 {
        ((rate as f64) * 0.25).max(16_384.0)
    }

    /// 为即将落盘的 `bytes` 字节申请全局带宽配额；超速时按 GCRA 排队异步等待，支持随时取消或 Drop 退账。
    pub async fn acquire(&self, bytes: usize, cancel: &CancellationToken) -> DmcResult<()> {
        if bytes == 0 {
            return Ok(());
        }
        // 未开启限速时直接无锁返回，不触碰互斥锁。
        if self.rate_bytes_per_sec.load(Ordering::Relaxed) == 0 {
            return Ok(());
        }

        let mut remaining = bytes as f64;
        while remaining > 0.0 {
            if cancel.is_cancelled() {
                return Err(DmcError::cancelled(
                    "Download cancelled during rate limit wait.",
                ));
            }
            let rate = self.rate_bytes_per_sec.load(Ordering::Relaxed);
            if rate == 0 {
                return Ok(());
            }

            let rate_f = rate as f64;
            let burst = Self::burst_capacity(rate);
            let step = remaining.min(burst);
            remaining -= step;

            let increment = Duration::from_secs_f64(step / rate_f);
            let burst_tolerance = Duration::from_secs_f64(burst / rate_f);

            // 先在极短临界区内推进共享 `tat` 完成排队预占，随后立刻释锁到锁外 `sleep`，保证多协程严格串行错峰。
            let wait_info = {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let now = Instant::now();
                let base = st.tat.max(now);
                let new_tat = base + increment;
                st.tat = new_tat;
                let reserved_epoch = st.epoch;

                let ahead = new_tat.duration_since(now);
                let wait = ahead.saturating_sub(burst_tolerance);
                (wait > Duration::ZERO).then(|| (wait, now + wait, reserved_epoch))
            };

            if let Some((wait, deadline, reserved_epoch)) = wait_info {
                let mut guard = ReservationDropGuard {
                    state: &self.state,
                    reserved_epoch,
                    deadline,
                    increment,
                    completed: false,
                };

                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        return Err(DmcError::cancelled(
                            "Download cancelled during rate limit wait.",
                        ));
                    }
                    _ = tokio::time::sleep(wait) => {
                        guard.completed = true;
                    }
                }
            }
        }
        Ok(())
    }
}
