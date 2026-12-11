//! Bandwidth limiting: a token bucket shared by every data stream it is passed to.
//!
//! One `RateLimiter` can be shared (via `Arc`) by several transfers to cap their
//! combined rate, or given to a single transfer. The rate can be changed while
//! transfers are running.
//!
//! Model: callers take `n` bytes of budget up front and may go into debt; the
//! debt is then waited out at the configured rate. Debt keeps concurrent callers
//! fair (each later caller waits for everyone before it) and needs no bucket
//! capacity larger than one request. Callers take budget in slices of at most
//! [`SLICE_BYTES`], so a low rate delays a stream by a fraction of a second per
//! slice instead of minutes per 1 MiB chunk.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio::time::Instant;

/// Lowest accepted non-zero limit (16 KiB/s). Lower rates would make each slice
/// take seconds and are not useful for file transfer.
pub const MIN_RATE_BPS: u64 = 16 * 1024;

/// Budget taken per network read or write while a limit is active.
pub(crate) const SLICE_BYTES: usize = 64 * 1024;

/// Unused budget is capped at this much time's worth of bytes, so an idle
/// limiter cannot release a large burst later.
const BURST_WINDOW: Duration = Duration::from_millis(100);

/// Waiters re-check the rate at least this often, so raising or removing a
/// limit also speeds up streams that are already waiting.
const RECHECK: Duration = Duration::from_millis(250);

#[derive(Debug)]
struct Bucket {
    /// Available bytes; negative while callers are waiting out debt.
    tokens: f64,
    last: Instant,
}

#[derive(Debug)]
pub struct RateLimiter {
    /// 0 = unlimited.
    rate_bps: AtomicU64,
    bucket: Mutex<Bucket>,
}

impl RateLimiter {
    /// `rate_bps` is bytes per second; 0 means unlimited. Non-zero values below
    /// [`MIN_RATE_BPS`] are raised to it.
    pub fn new(rate_bps: u64) -> Self {
        Self {
            rate_bps: AtomicU64::new(normalize(rate_bps)),
            bucket: Mutex::new(Bucket {
                tokens: 0.0,
                last: Instant::now(),
            }),
        }
    }

    /// Changes the limit for all streams using this limiter, including ones
    /// already waiting (within [`RECHECK`]). 0 means unlimited.
    pub fn set_rate_bps(&self, rate_bps: u64) {
        self.rate_bps.store(normalize(rate_bps), Ordering::Relaxed);
    }

    pub fn rate_bps(&self) -> u64 {
        self.rate_bps.load(Ordering::Relaxed)
    }

    /// Waits until `n` bytes may be sent or received. Returns at once when
    /// unlimited. Cancel-safe: dropping the future returns the budget.
    pub async fn acquire(&self, n: usize) {
        let rate = self.rate_bps();
        if rate == 0 || n == 0 {
            return;
        }
        // Bytes that must drain at the configured rate before this caller may go.
        let mut debt = {
            let mut b = self.bucket.lock().unwrap();
            let now = Instant::now();
            let cap = rate as f64 * BURST_WINDOW.as_secs_f64();
            let refill = now.duration_since(b.last).as_secs_f64() * rate as f64;
            b.tokens = (b.tokens + refill).min(cap) - n as f64;
            b.last = now;
            if b.tokens >= 0.0 {
                return;
            }
            -b.tokens
        };
        let refund = Refund {
            limiter: self,
            bytes: n,
        };
        // Drain the debt in short steps at whatever the rate is now.
        loop {
            let rate = self.rate_bps();
            if rate == 0 {
                break;
            }
            let step = Duration::from_secs_f64(debt / rate as f64).min(RECHECK);
            tokio::time::sleep(step).await;
            debt -= step.as_secs_f64() * rate as f64;
            if debt <= 0.5 {
                break;
            }
        }
        std::mem::forget(refund);
    }
}

/// Returns taken budget if the waiting caller is dropped (cancelled transfer),
/// so other transfers sharing the limiter are not slowed by bytes never sent.
struct Refund<'a> {
    limiter: &'a RateLimiter,
    bytes: usize,
}

impl Drop for Refund<'_> {
    fn drop(&mut self) {
        let mut b = self.limiter.bucket.lock().unwrap();
        b.tokens += self.bytes as f64;
    }
}

fn normalize(rate_bps: u64) -> u64 {
    if rate_bps == 0 {
        0
    } else {
        rate_bps.max(MIN_RATE_BPS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn take(l: &RateLimiter, total: usize) {
        let mut left = total;
        while left > 0 {
            let n = left.min(SLICE_BYTES);
            l.acquire(n).await;
            left -= n;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn unlimited_never_waits() {
        let l = RateLimiter::new(0);
        let t = Instant::now();
        take(&l, 100 << 20).await;
        assert_eq!(t.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn enforces_rate() {
        let l = RateLimiter::new(1 << 20); // 1 MiB/s
        let t = Instant::now();
        take(&l, 5 << 20).await;
        let s = t.elapsed().as_secs_f64();
        assert!((4.8..=5.2).contains(&s), "took {s}s for 5 MiB at 1 MiB/s");
    }

    #[tokio::test(start_paused = true)]
    async fn shared_limit_applies_to_combined_traffic() {
        let l = std::sync::Arc::new(RateLimiter::new(1 << 20));
        let t = Instant::now();
        let tasks: Vec<_> = (0..4)
            .map(|_| {
                let l = l.clone();
                tokio::spawn(async move { take(&l, 1 << 20).await })
            })
            .collect();
        for h in tasks {
            h.await.unwrap();
        }
        let s = t.elapsed().as_secs_f64();
        assert!(
            (3.8..=4.2).contains(&s),
            "4 x 1 MiB at a shared 1 MiB/s took {s}s"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn rate_change_takes_effect() {
        let l = RateLimiter::new(1 << 20);
        take(&l, 1 << 20).await;
        l.set_rate_bps(0);
        let t = Instant::now();
        take(&l, 50 << 20).await;
        assert_eq!(t.elapsed(), Duration::ZERO);
        l.set_rate_bps(2 << 20);
        let t = Instant::now();
        take(&l, 4 << 20).await;
        let s = t.elapsed().as_secs_f64();
        assert!((1.8..=2.2).contains(&s), "took {s}s for 4 MiB at 2 MiB/s");
    }

    #[tokio::test(start_paused = true)]
    async fn raising_the_limit_speeds_up_a_waiting_caller() {
        let l = std::sync::Arc::new(RateLimiter::new(MIN_RATE_BPS));
        take(&l, SLICE_BYTES).await; // drain the bucket
        let t = Instant::now();
        // At 16 KiB/s this would wait 64 s.
        let waiter = {
            let l = l.clone();
            tokio::spawn(async move { l.acquire(1 << 20).await })
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        l.set_rate_bps(0);
        waiter.await.unwrap();
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    }

    #[test]
    fn tiny_rates_are_raised_to_minimum() {
        assert_eq!(RateLimiter::new(1).rate_bps(), MIN_RATE_BPS);
        assert_eq!(RateLimiter::new(0).rate_bps(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_wait_refunds_budget() {
        let l = RateLimiter::new(1 << 20);
        take(&l, 1 << 20).await; // drain the bucket
        // A waiter that is dropped before its turn must not delay the next caller.
        let _ = tokio::time::timeout(Duration::from_millis(1), l.acquire(10 << 20)).await;
        let t = Instant::now();
        l.acquire(SLICE_BYTES).await;
        assert!(
            t.elapsed() < Duration::from_millis(200),
            "{:?}",
            t.elapsed()
        );
    }
}
