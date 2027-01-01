//! Keeps downloads just below the speed at which they would fill the router's queue, so that games keep their ping.
//! What a download receives waits at the provider, where no mark or order of this PC matters. Only asking for less helps.

use std::collections::VecDeque;

/// Extra delay in ms that a game doesn't notice.
const FINE: f64 = 15.0;
const SLOWEST: f64 = 250e3;

#[derive(Default)]
pub struct Pace {
    /// The latest answers in ms. The best of them shows the connection without a queue.
    pings: VecDeque<f64>,
    cap: f64,
    /// The speed at which the queue last began to fill.
    full: f64,
}

impl Pace {
    /// Once a second. `rate` is what downloads use now, in bytes per second. Returns their cap; 0 means none.
    pub fn update(&mut self, ping: Option<f64>, rate: f64, wanted: bool) -> u64 {
        // No answer under load is as bad as a slow one.
        self.pings.push_back(ping.unwrap_or(1000.0));
        if self.pings.len() > 600 {
            self.pings.pop_front();
        }
        if !wanted || rate <= 0.0 {
            self.cap = 0.0;
            return 0;
        }
        let base = self.pings.iter().copied().fold(f64::MAX, f64::min);
        // One slow answer alone is normal on Wi-Fi, unless it is very slow.
        let late = |n: usize, by: f64| self.pings.iter().rev().take(n).all(|p| p - base > by);
        if late(2, FINE) || late(1, 4.0 * FINE) {
            let now = if self.cap > 0.0 { self.cap.min(rate) } else { rate };
            self.full = now;
            self.cap = (now * 0.75).max(SLOWEST);
        } else if self.cap > 0.0 {
            // Careful near the speed that was too much. Never far above what is really used.
            let step = if self.cap < self.full * 0.9 { 1.05 } else { 1.01 };
            self.cap = (self.cap * step).min(rate * 1.5).max(SLOWEST);
        }
        self.cap as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line of 10 MB/s, whose router queues whatever is too much.
    #[test]
    fn empties_the_queue_and_keeps_the_speed() {
        const LINE: f64 = 10e6;
        let (mut p, mut queue, mut cap) = (Pace::default(), 0.0f64, 0);
        (0..5).for_each(|_| assert_eq!(p.update(Some(20.0), 0.0, true), 0));
        let (mut pings, mut total) = (vec![], 0.0);
        for second in 0..120 {
            let sent = if cap == 0 { LINE * 1.3 } else { (cap as f64).min(LINE * 1.3) };
            queue = (queue + sent - LINE).clamp(0.0, 3e6);
            let ping = 20.0 + queue / LINE * 1000.0;
            cap = p.update(Some(ping), sent.min(LINE), true);
            if second >= 20 {
                pings.push(ping);
                total += sent.min(LINE);
            }
        }
        pings.sort_by(f64::total_cmp);
        assert!(pings[75] < 25.0 && pings[99] < 80.0, "{pings:?}");
        assert!(total / 100.0 > LINE * 0.7, "too slow: {total}");
        assert_eq!(p.update(Some(500.0), LINE, false), 0, "holds downloads back for nobody");
        assert!(Pace::default().update(None, 1.0, true) == 0, "nothing to compare with yet");
    }
}
