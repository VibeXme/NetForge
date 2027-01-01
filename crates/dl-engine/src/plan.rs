//! Decides who downloads which bytes. No I/O, so all of it can be tested.

use std::collections::HashMap;

const MIB: u64 = 1024 * 1024;
/// Below this, a range is repeated by a faster adapter instead of split.
const MIN_SPLIT: u64 = MIB;

pub fn chunk_size(size: u64) -> u64 {
    (size / 64).clamp(2 * MIB, 8 * MIB)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chunk {
    pub start: u64,
    pub len: u64,
    /// Bytes on disk, counted from `start` without gaps.
    pub done: u64,
    /// The adapter that fetched the latest bytes.
    pub adapter: Option<String>,
}

#[derive(Debug)]
struct Attempt {
    chunk: usize,
    at: u64,
    adapter: String,
}

pub type Lease = u64;

#[derive(Debug)]
pub struct Board {
    pub chunks: Vec<Chunk>,
    /// Bytes per second, a moving average for each adapter.
    pub speeds: HashMap<String, f64>,
    /// Bytes fetched by each adapter since the last speed sample.
    fresh: HashMap<String, u64>,
    attempts: HashMap<Lease, Attempt>,
    next: Lease,
    splits: bool,
}

impl Board {
    pub fn new(chunks: Vec<Chunk>, splits: bool) -> Self {
        Board { chunks, speeds: HashMap::new(), fresh: HashMap::new(), attempts: HashMap::new(), next: 0, splits }
    }

    pub fn striped(size: u64) -> Self {
        let step = chunk_size(size);
        let chunks = (0..size.div_ceil(step)).map(|i| Chunk { start: i * step, len: step.min(size - i * step), done: 0, adapter: None });
        Board::new(chunks.collect(), true)
    }

    /// One piece that can't be split, for servers without range support.
    pub fn single(size: Option<u64>) -> Self {
        Board::new(vec![Chunk { start: 0, len: size.unwrap_or(u64::MAX), done: 0, adapter: None }], false)
    }

    pub fn done(&self) -> u64 {
        self.chunks.iter().map(|c| c.done).sum()
    }

    pub fn finished(&self) -> bool {
        self.chunks.iter().all(|c| c.done == c.len)
    }

    /// Seconds that `bytes` take on one of the adapter's connections, if its speed is known.
    fn eta(&self, adapter: &str, bytes: u64, extra: usize) -> Option<f64> {
        let speed = *self.speeds.get(adapter)?;
        let sharing = self.attempts.values().filter(|a| a.adapter == adapter).count() + extra;
        (speed > 0.0).then(|| bytes as f64 * sharing.max(1) as f64 / speed)
    }

    fn lease(&mut self, chunk: usize, adapter: &str) -> Lease {
        self.next += 1;
        self.attempts.insert(self.next, Attempt { chunk, at: self.chunks[chunk].done, adapter: adapter.into() });
        self.next
    }

    /// Gives an idle connection something to do.
    pub fn take(&mut self, adapter: &str) -> Option<Lease> {
        let busy = |b: &Board, i: usize| b.attempts.values().filter(|a| a.chunk == i).count();
        if let Some(i) = (0..self.chunks.len()).find(|&i| self.chunks[i].done < self.chunks[i].len && busy(self, i) == 0) {
            return Some(self.lease(i, adapter));
        }
        if !self.splits {
            return None;
        }
        // Everything is taken, so help whoever would finish last. An unknown speed counts as slow.
        let (i, theirs, owner) = self
            .attempts
            .values()
            .filter(|a| busy(self, a.chunk) == 1)
            .map(|a| {
                let c = &self.chunks[a.chunk];
                (a.chunk, self.eta(&a.adapter, c.len - c.done, 0).unwrap_or(f64::INFINITY), a.adapter.clone())
            })
            .filter(|&(i, ..)| self.chunks[i].done < self.chunks[i].len)
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))?;
        let left = self.chunks[i].len - self.chunks[i].done;
        let mine = self.eta(adapter, left, 1);
        if left >= MIN_SPLIT {
            // Both halves should end together.
            let share = match mine {
                Some(m) if theirs.is_finite() => theirs / (theirs + m),
                _ => 0.5,
            };
            let give = ((left as f64 * share) as u64).clamp(left / 8, left - left / 8);
            let c = &mut self.chunks[i];
            c.len -= give;
            let start = c.start + c.len;
            self.chunks.insert(i + 1, Chunk { start, len: give, done: 0, adapter: None });
            for a in self.attempts.values_mut().filter(|a| a.chunk > i) {
                a.chunk += 1;
            }
            return Some(self.lease(i + 1, adapter));
        }
        let faster = owner != adapter && mine.is_some_and(|m| m * 2.0 < theirs);
        faster.then(|| self.lease(i, adapter))
    }

    /// The next byte this lease should fetch, and the end of its range. They are equal when nothing is left.
    pub fn range(&self, lease: Lease) -> (u64, u64) {
        let Some(a) = self.attempts.get(&lease) else { return (0, 0) };
        let c = &self.chunks[a.chunk];
        if c.done == c.len { (c.start + c.len, c.start + c.len) } else { (c.start + a.at.min(c.len), c.start + c.len) }
    }

    /// Records bytes that are in the file. Returns true if this completed the chunk.
    pub fn wrote(&mut self, lease: Lease, bytes: u64) -> bool {
        let Some(a) = self.attempts.get_mut(&lease) else { return false };
        a.at += bytes;
        *self.fresh.entry(a.adapter.clone()).or_default() += bytes;
        let c = &mut self.chunks[a.chunk];
        // The range may have been split meanwhile.
        let at = a.at.min(c.len);
        if at <= c.done {
            return false;
        }
        c.done = at;
        c.adapter = Some(a.adapter.clone());
        c.done == c.len
    }

    /// A body of unknown length has ended, so what came is all there is.
    pub fn ends_here(&mut self, lease: Lease) {
        if let Some(a) = self.attempts.get(&lease) {
            self.chunks[a.chunk].len = a.at;
        }
    }

    /// A single stream can't continue, only start again.
    pub fn restart(&mut self, lease: Lease) {
        if let Some(a) = self.attempts.get_mut(&lease) {
            a.at = 0;
            self.chunks[a.chunk].done = 0;
        }
    }

    pub fn release(&mut self, lease: Lease) {
        self.attempts.remove(&lease);
    }

    /// For helper programs, which report bytes without a range.
    pub fn credit(&mut self, adapter: &str, bytes: u64) {
        *self.fresh.entry(adapter.into()).or_default() += bytes;
    }

    /// How many connections fetch each chunk now. Two means they race.
    pub fn busy(&self) -> Vec<u8> {
        let mut out = vec![0; self.chunks.len()];
        for a in self.attempts.values() {
            out[a.chunk] += 1;
        }
        out
    }

    pub fn sample(&mut self, secs: f64) {
        for (adapter, speed) in &mut self.speeds {
            self.fresh.entry(adapter.clone()).or_default();
            if *speed < 1.0 {
                *speed = 0.0;
            }
        }
        for (adapter, bytes) in std::mem::take(&mut self.fresh) {
            let now = bytes as f64 / secs;
            self.speeds.entry(adapter).and_modify(|s| *s = *s * 0.7 + now * 0.3).or_insert(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chunks must cover the file exactly once, in order.
    fn covers(b: &Board, size: u64) {
        let mut at = 0;
        for c in &b.chunks {
            assert_eq!(c.start, at);
            assert!(c.done <= c.len);
            at += c.len;
        }
        assert_eq!(at, size);
    }

    #[test]
    fn sizes() {
        assert_eq!(chunk_size(1), 2 * MIB);
        assert_eq!(chunk_size(u64::MAX), 8 * MIB);
        let b = Board::striped(5 * MIB + 3);
        covers(&b, 5 * MIB + 3);
        assert_eq!(b.chunks.len(), 3);
        assert!(Board::striped(0).finished());
    }

    #[test]
    fn a_split_gives_the_faster_adapter_more() {
        let mut b = Board::striped(2 * MIB);
        b.speeds = HashMap::from([("slow".into(), 1e6), ("fast".into(), 3e6)]);
        let slow = b.take("slow").unwrap();
        let fast = b.take("fast").unwrap();
        covers(&b, 2 * MIB);
        let len = |b: &Board, l| b.range(l).1 - b.range(l).0;
        assert!(len(&b, fast) > 2 * len(&b, slow));
        // Bytes already on their way past the split must not count twice.
        b.wrote(slow, 2 * MIB);
        assert_eq!(b.done(), 2 * MIB - len(&b, fast));
    }

    #[test]
    fn a_small_tail_is_repeated_only_by_a_faster_adapter() {
        let mut b = Board::striped(MIB / 2);
        let slow = b.take("slow").unwrap();
        assert!(b.take("fast").is_none(), "its speed is unknown");
        b.speeds = HashMap::from([("slow".into(), 1e4), ("fast".into(), 1e7)]);
        assert!(b.take("slow").is_none());
        let fast = b.take("fast").unwrap();
        assert!(b.take("fast").is_none(), "one copy is enough");
        assert!(b.wrote(fast, MIB / 2));
        assert!(!b.wrote(slow, 10));
        assert!(b.finished());
        let (from, to) = b.range(slow);
        assert_eq!(from, to, "the slow copy has nothing left to do");
    }

    #[test]
    fn a_lost_adapter_gives_its_work_back() {
        let mut b = Board::striped(2 * MIB);
        let a = b.take("a").unwrap();
        b.wrote(a, 100);
        b.release(a);
        let c = b.take("b").unwrap();
        assert_eq!(b.range(c), (100, 2 * MIB));
    }

    #[test]
    fn single_streams_are_never_shared() {
        let mut b = Board::single(None);
        let a = b.take("a").unwrap();
        assert!(b.take("b").is_none());
        b.wrote(a, 5);
        b.ends_here(a);
        assert!(b.finished() && b.done() == 5);
    }

    /// Adapters of random speed join, fail and steal; every byte must still be covered.
    #[test]
    fn random_runs_always_finish() {
        let mut seed = 7u64;
        let mut rnd = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for _ in 0..200 {
            let size = rnd(30 * MIB) + 1;
            let mut b = Board::striped(size);
            let mut leases: Vec<Lease> = vec![];
            for step in 0.. {
                assert!(step < 1_000_000, "stuck");
                if b.finished() { break; }
                let name = ["a", "b", "c"][rnd(3) as usize];
                if leases.len() < 12 {
                    leases.extend(b.take(name));
                }
                if leases.is_empty() { continue; }
                let i = rnd(leases.len() as u64) as usize;
                let (from, to) = b.range(leases[i]);
                if from == to || rnd(20) == 0 {
                    b.release(leases.swap_remove(i));
                } else {
                    b.wrote(leases[i], (rnd(MIB) + 1).min(to - from));
                }
                if rnd(5) == 0 { b.sample(0.25); }
            }
            covers(&b, size);
            assert_eq!(b.done(), size);
        }
    }
}
