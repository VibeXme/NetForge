//! Brings the wishes of the rules to the parts of Windows that fulfil them.

use std::io;
use std::path::Path;

use crate::core::{Enforcer, Outcome, Wanted};
use crate::marks::Marks;
use crate::metric::Metrics;
use crate::wfp::Engine;

pub const METRICS: &str = "metrics.json";
pub const MARKS: &str = "marks.on";

pub struct Windows {
    engine: Engine,
    metrics: Metrics,
    marks: Marks,
}

impl Windows {
    pub fn open(dynamic: bool, folder: &Path) -> io::Result<Self> {
        Ok(Windows { engine: Engine::open(dynamic)?, metrics: Metrics::open(folder.join(METRICS))?, marks: Marks::open(folder.join(MARKS)) })
    }
}

impl Enforcer for Windows {
    fn apply(&mut self, wanted: &Wanted) -> io::Result<Outcome> {
        let default = self.metrics.prefer(wanted.default.as_ref()).err().map(|e| format!("the default connection couldn't be set: {e}"));
        self.marks.set(wanted.marks.clone());
        let plans: Vec<_> = wanted.programs.iter().map(|(p, a)| (p.as_str(), a.clone())).collect();
        let programs = self.engine.apply(&plans)?.into_iter().map(|r| r.err().map(|e| e.to_string())).collect();
        Ok(Outcome { programs, default })
    }

    fn problem(&self) -> Option<String> {
        self.marks.problem()
    }
}
