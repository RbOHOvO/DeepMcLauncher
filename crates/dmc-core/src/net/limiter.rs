//! 异步无锁快路径 Token Bucket 全局下载带宽限速器（`BandwidthLimiter`）。
//! Asynchronous token-bucket global bandwidth limiter (`BandwidthLimiter`).

use std::sync::RwLock;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};

/// Async token-bucket global bandwidth limiter shared across all download workers.
#[derive(Debug)]
pub struct BandwidthLimiter {
    rate_bytes_per_sec: RwLock<Option<u64>>,
    bucket: Mutex<TokenBucketState>,
}

#[derive(Debug)]
struct TokenBucketState {
    available_tokens: f64,
    last_refill: Instant,
}

impl Default for BandwidthLimiter {
    fn default() -> Self {
        Self::new(None)
    }
}

impl BandwidthLimiter {
    pub fn new(limit_bytes_per_sec: Option<u64>) -> Self {
        let normalized = limit_bytes_per_sec.filter(|&r| r > 0);
        let initial_burst = normalized.map_or(0.0, Self::burst_capacity);
        Self {
            rate_bytes_per_sec: RwLock::new(normalized),
            bucket: Mutex::new(TokenBucketState {
                available_tokens: initial_burst,
                last_refill: Instant::now(),
            }),
        }
    }

    /// Updates or disables (`None` / `Some(0)`) the global download speed limit on the fly.
    pub fn set_limit_bytes_per_sec(&self, limit_bytes_per_sec: Option<u64>) {
        let normalized = limit_bytes_per_sec.filter(|&r| r > 0);
        if let Ok(mut guard) = self.rate_bytes_per_sec.write() {
            *guard = normalized;
        }
    }

    pub fn limit_bytes_per_sec(&self) -> Option<u64> {
        self.rate_bytes_per_sec.read().ok().and_then(|g| *g)
    }

    fn burst_capacity(rate: u64) -> f64 {
        ((rate as f64) * 0.25).max(16_384.0)
    }

    /// Consumes `bytes` from the global token bucket, sleeping asynchronously if needed
    /// while respecting `cancel`. Fast-paths with zero locking when unlimited.
    pub async fn acquire(&self, bytes: usize, cancel: &CancellationToken) -> DmcResult<()> {
        if bytes == 0 {
            return Ok(());
        }
        let Some(initial_rate) = self.limit_bytes_per_sec() else {
            return Ok(());
        };
        if initial_rate == 0 {
            return Ok(());
        }

        let mut remaining = bytes as f64;
        while remaining > 0.0 {
            if cancel.is_cancelled() {
                return Err(DmcError::cancelled(
                    "Download cancelled during rate limit wait.",
                ));
            }
            let Some(rate) = self.limit_bytes_per_sec() else {
                return Ok(());
            };
            let rate_f = rate as f64;
            let burst = Self::burst_capacity(rate);
            let step = remaining.min(burst);

            let wait_duration = {
                let mut state = self.bucket.lock().await;
                let now = Instant::now();
                let elapsed = now.duration_since(state.last_refill).as_secs_f64();
                state.last_refill = now;
                state.available_tokens = (state.available_tokens + elapsed * rate_f).min(burst);

                if state.available_tokens >= step {
                    state.available_tokens -= step;
                    remaining -= step;
                    None
                } else {
                    let deficit = step - state.available_tokens;
                    state.available_tokens = 0.0;
                    remaining -= step;
                    Some(Duration::from_secs_f64(deficit / rate_f))
                }
            };

            if let Some(wait) = wait_duration {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        return Err(DmcError::cancelled("Download cancelled during rate limit wait."));
                    }
                    _ = tokio::time::sleep(wait) => {}
                }
            }
        }
        Ok(())
    }
}
