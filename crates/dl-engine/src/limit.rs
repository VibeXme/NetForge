//! Speed caps that several connections share.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Inner {
    rate: u64,
    /// When the bytes booked so far are paid for.
    until: Instant,
    /// Counts changes of the rate, which end every wait.
    version: u64,
}

pub struct Limiter(Mutex<Inner>);

impl Limiter {
    /// Bytes per second; 0 means no cap.
    pub fn new(rate: u64) -> Self {
        Limiter(Mutex::new(Inner { rate, until: Instant::now(), version: 0 }))
    }

    pub fn set(&self, rate: u64) {
        let mut s = self.0.lock().unwrap();
        if s.rate != rate {
            *s = Inner { rate, until: Instant::now(), version: s.version + 1 };
        }
    }

    pub fn rate(&self) -> u64 {
        self.0.lock().unwrap().rate
    }

    /// Books `bytes`, and returns when they are paid for.
    fn book(&self, bytes: u64, now: Instant) -> (Instant, u64) {
        let mut s = self.0.lock().unwrap();
        if s.rate > 0 {
            // Unused time isn't saved up, so a pause is never followed by a burst.
            s.until = s.until.max(now) + Duration::from_secs_f64(bytes as f64 / s.rate as f64);
            return (s.until, s.version);
        }
        (now, s.version)
    }
}

/// Waits until every cap allows `bytes` more.
pub async fn pass(limits: &[Arc<Limiter>], bytes: u64) {
    for limit in limits {
        let (until, version) = limit.book(bytes, Instant::now());
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || limit.0.lock().unwrap().version != version {
                break;
            }
            tokio::time::sleep(left.min(Duration::from_millis(250))).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_share_the_cap() {
        let l = Limiter::new(1000);
        let t = Instant::now() + Duration::from_secs(1);
        let wait = |bytes, now| l.book(bytes, now).0 - now;
        assert_eq!(wait(500, t), Duration::from_millis(500));
        assert_eq!(wait(500, t), Duration::from_secs(1));
        assert_eq!(wait(100, t + Duration::from_secs(9)), Duration::from_millis(100));
        l.set(0);
        assert_eq!(wait(1 << 40, t), Duration::ZERO);
    }
}
