//! 异步无锁快路径 GCRA 全局带宽限速器（带纪元号 `epoch` 与 `Drop` 自动退还守卫）。
//! Lock-free fast-path GCRA bandwidth limiter with rate-epoch tracking and RAII drop refund.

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

/// RAII guard that automatically refunds unspent `tat` reservation when a sleeping `acquire`
/// future is cancelled OR dropped by an outer `tokio::select!` (e.g. hot mirror switch), while
/// ignoring stale epochs if `set_limit_bytes_per_sec` updated the rate in the meantime.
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
                if st.epoch == self.reserved_epoch {
                    if let Some(adjusted) = st.tat.checked_sub(unspent) {
                        st.tat = adjusted;
                    }
                }
            }
        }
    }
}

/// Async GCRA global bandwidth limiter shared across all download workers.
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

    /// Updates or disables (`None` / `Some(0)`) the global download speed limit on the fly,
    /// advancing `epoch` so cancelled sleepers from the previous rate never corrupt new `tat`.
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

    pub fn limit_bytes_per_sec(&self) -> Option<u64> {
        let rate = self.rate_bytes_per_sec.load(Ordering::Relaxed);
        (rate > 0).then_some(rate)
    }

    fn burst_capacity(rate: u64) -> f64 {
        ((rate as f64) * 0.25).max(16_384.0)
    }

    /// Reserves `bytes` against the global bandwidth schedule, sleeping asynchronously if needed
    /// while respecting `cancel` and refunding unspent time if dropped early.
    pub async fn acquire(&self, bytes: usize, cancel: &CancellationToken) -> DmcResult<()> {
        if bytes == 0 {
            return Ok(());
        }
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
