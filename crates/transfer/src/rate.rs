//! Token-bucket bandwidth limiter shared by the streams of one transfer.

use std::time::{Duration, Instant};

use tokio::sync::Mutex;

#[derive(Debug)]
pub struct RateLimiter {
    bytes_per_sec: f64,
    burst: f64,
    state: Mutex<(f64, Instant)>,
}

impl RateLimiter {
    /// `None` when `bytes_per_sec` is 0 (unlimited).
    pub fn new(bytes_per_sec: u64) -> Option<Self> {
        if bytes_per_sec == 0 {
            return None;
        }
        let rate = bytes_per_sec as f64;
        // Allow ~100 ms worth of burst, but at least one 256 KiB chunk.
        let burst = (rate / 10.0).max(256.0 * 1024.0);
        Some(Self {
            bytes_per_sec: rate,
            burst,
            state: Mutex::new((burst, Instant::now())),
        })
    }

    /// Wait until `n` bytes may be sent.
    pub async fn acquire(&self, n: usize) {
        let n = n as f64;
        let wait = {
            let mut st = self.state.lock().await;
            let now = Instant::now();
            let elapsed = now.duration_since(st.1).as_secs_f64();
            st.0 = (st.0 + elapsed * self.bytes_per_sec).min(self.burst);
            st.1 = now;
            st.0 -= n;
            if st.0 < 0.0 {
                Duration::from_secs_f64(-st.0 / self.bytes_per_sec)
            } else {
                Duration::ZERO
            }
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_is_unlimited() {
        assert!(RateLimiter::new(0).is_none());
    }

    #[tokio::test]
    async fn limits_throughput() {
        let rl = RateLimiter::new(1024 * 1024).unwrap();
        let start = Instant::now();
        // burst (256 KiB) + 768 KiB more at 1 MiB/s => ~0.75 s
        for _ in 0..16 {
            rl.acquire(64 * 1024).await;
        }
        let el = start.elapsed();
        assert!(el >= Duration::from_millis(650), "{el:?}");
        assert!(el < Duration::from_millis(1500), "{el:?}");
    }
}
