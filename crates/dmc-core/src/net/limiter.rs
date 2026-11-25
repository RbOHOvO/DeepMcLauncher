//! 异步无锁快路径 GCRA 全局下载带宽限速器（`BandwidthLimiter`）。
//! Lock-free fast-path GCRA (Generic Cell Rate Algorithm) global bandwidth limiter.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};

/// Async GCRA global bandwidth limiter shared across all download workers.
///
/// Uses an [`AtomicU64`] (`0` = unlimited) for a true zero-lock fast path when unthrottled,
/// and monotonic Theoretical Arrival Time (`next_allowed`) reservations so `N` concurrent
/// workers queue sequentially instead of multiplying throughput by `N`.
#[derive(Debug)]
pub struct BandwidthLimiter {
    rate_bytes_per_sec: AtomicU64,
    next_allowed: Mutex<Instant>,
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
            next_allowed: Mutex::new(Instant::now()),
        }
    }

    /// Updates or disables (`None` / `Some(0)`) the global download speed limit on the fly.
    pub fn set_limit_bytes_per_sec(&self, limit_bytes_per_sec: Option<u64>) {
        let next_rate = limit_bytes_per_sec.unwrap_or(0);
        let prev_rate = self.rate_bytes_per_sec.swap(next_rate, Ordering::Relaxed);
        if prev_rate != next_rate {
            if let Ok(mut tat) = self.next_allowed.lock() {
                *tat = Instant::now();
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
    /// while respecting `cancel`. Fast-paths with a single atomic load when unlimited.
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

            let wait_and_deadline = {
                let mut tat = self
                    .next_allowed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let now = Instant::now();
                let base = (*tat).max(now);
                let new_tat = base + increment;
                *tat = new_tat;

                let ahead = new_tat.duration_since(now);
                let wait = ahead.saturating_sub(burst_tolerance);
                (wait > Duration::ZERO).then(|| (wait, now + wait))
            };

            if let Some((wait, deadline)) = wait_and_deadline {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        let now = Instant::now();
                        let unspent = deadline.saturating_duration_since(now).min(increment);
                        if unspent > Duration::ZERO {
                            if let Ok(mut tat) = self.next_allowed.lock() {
                                if let Some(adjusted) = tat.checked_sub(unspent) {
                                    *tat = adjusted;
                                }
                            }
                        }
                        return Err(DmcError::cancelled(
                            "Download cancelled during rate limit wait.",
                        ));
                    }
                    _ = tokio::time::sleep(wait) => {}
                }
            }
        }
        Ok(())
    }
}
