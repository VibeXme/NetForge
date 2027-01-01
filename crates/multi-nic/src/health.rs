//! How good a connection is for games and calls, from its latest pings.

use std::collections::VecDeque;
use std::time::Duration;

use serde::Serialize;

const KEPT: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    /// The latest answer.
    pub rtt_ms: Option<f64>,
    /// The usual change from one answer to the next.
    pub jitter_ms: Option<f64>,
    /// Percent without an answer.
    pub loss: f64,
}

#[derive(Default)]
pub struct Pings(VecDeque<Option<f64>>);

impl Pings {
    pub fn add(&mut self, rtt: Option<Duration>) {
        self.0.push_back(rtt.map(|t| t.as_secs_f64() * 1000.0));
        if self.0.len() > KEPT {
            self.0.pop_front();
        }
    }

    pub fn health(&self) -> Health {
        let known: Vec<f64> = self.0.iter().flatten().copied().collect();
        let steps = known.len().saturating_sub(1);
        let jitter = (steps > 0).then(|| known.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / steps as f64);
        let lost = self.0.len() - known.len();
        Health { rtt_ms: self.0.back().copied().flatten(), jitter_ms: jitter, loss: 100.0 * lost as f64 / self.0.len().max(1) as f64 }
    }

    /// Lower is better. A lost packet hurts a game more than some delay. Nothing until there is enough to judge.
    fn cost(&self) -> Option<f64> {
        let mut known: Vec<f64> = self.0.iter().flatten().copied().collect();
        if self.0.len() < 5 || known.is_empty() {
            return None;
        }
        known.sort_by(f64::total_cmp);
        let h = self.health();
        Some(known[known.len() / 2] + 2.0 * h.jitter_ms.unwrap_or(0.0) + 10.0 * h.loss)
    }
}

/// The best of several. With only one there is nothing to recommend.
pub fn best<'a>(all: impl Iterator<Item = (&'a str, &'a Pings)>) -> Option<&'a str> {
    let costs: Vec<_> = all.filter_map(|(id, p)| Some((id, p.cost()?))).collect();
    costs.iter().min_by(|a, b| a.1.total_cmp(&b.1)).filter(|_| costs.len() > 1).map(|b| b.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pings(all: &[Option<u64>]) -> Pings {
        let mut p = Pings::default();
        all.iter().for_each(|t| p.add(t.map(Duration::from_millis)));
        p
    }

    #[test]
    fn steady_beats_fast() {
        let (steady, shaky, lossy) = (pings(&[Some(30); 6]), pings(&[Some(10), Some(40), Some(10), Some(40), Some(10)]), pings(&[Some(10), Some(10), Some(10), Some(10), None]));
        assert_eq!(shaky.health(), Health { rtt_ms: Some(10.0), jitter_ms: Some(30.0), loss: 0.0 });
        assert_eq!((lossy.health().rtt_ms, lossy.health().loss), (None, 20.0));
        assert_eq!(best([("shaky", &shaky), ("steady", &steady), ("lossy", &lossy)].into_iter()), Some("steady"));
        assert_eq!(best([("steady", &steady), ("new", &pings(&[Some(1); 2]))].into_iter()), None);
        assert_eq!(pings(&[]).health(), Health::default());
    }
}
