//! What the user chose, and how much each adapter has loaded.

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Days, Local, NaiveDate};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Period {
    Day,
    Week,
    Month,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Budget {
    pub period: Period,
    pub bytes: u64,
    /// Otherwise it only warns.
    pub stop: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdapterPrefs {
    pub enabled: bool,
    pub nickname: String,
    /// `#rrggbb`, or empty for an automatic one.
    pub color: String,
    /// Bytes per second; 0 means no cap.
    pub cap: u64,
    pub budget: Option<Budget>,
}

impl Default for AdapterPrefs {
    fn default() -> Self {
        AdapterPrefs { enabled: true, nickname: String::new(), color: String::new(), cap: 0, budget: None }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppPrefs {
    /// Downloads at the same time.
    pub running: usize,
    pub slow: bool,
    /// Bytes per second for everything together while slow mode is on.
    pub slow_rate: u64,
    /// Unpacks archives as soon as they are loaded.
    pub auto_extract: bool,
    /// Then moves them to the Recycle Bin, if everything was all right.
    pub delete_archives: bool,
    /// Frees each archive while it is unpacked, so that the disk never holds both.
    pub save_space: bool,
    /// Loads new versions of NetForge, and installs them when it closes.
    pub auto_update: bool,
}

impl Default for AppPrefs {
    fn default() -> Self {
        AppPrefs { running: 3, slow: false, slow_rate: 1_000_000, auto_extract: false, delete_archives: false, save_space: false, auto_update: true }
    }
}

/// Bytes that NetForge itself loaded, for each adapter and day.
#[derive(Default)]
pub struct Usage(HashMap<String, BTreeMap<NaiveDate, u64>>);

pub fn today() -> NaiveDate {
    Local::now().date_naive()
}

fn start(period: Period, day: NaiveDate) -> NaiveDate {
    match period {
        Period::Day => day,
        Period::Week => day - Days::new(day.weekday().num_days_from_monday() as u64),
        Period::Month => day.with_day(1).unwrap(),
    }
}

impl Usage {
    pub fn add(&mut self, adapter: &str, day: NaiveDate, bytes: u64) {
        *self.0.entry(adapter.into()).or_default().entry(day).or_default() += bytes;
    }

    pub fn on(&self, adapter: &str, day: NaiveDate) -> u64 {
        self.0.get(adapter).and_then(|d| d.get(&day)).copied().unwrap_or(0)
    }

    pub fn within(&self, adapter: &str, period: Period, day: NaiveDate) -> u64 {
        self.0.get(adapter).map_or(0, |d| d.range(start(period, day)..=day).map(|(_, b)| b).sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods() {
        let day = |m, d| NaiveDate::from_ymd_opt(2027, m, d).unwrap();
        let mut u = Usage::default();
        // 1 March 2027 is a Monday.
        for (d, n) in [(day(2, 28), 1), (day(3, 1), 10), (day(3, 2), 100)] {
            u.add("a", d, n);
        }
        assert_eq!(u.within("a", Period::Day, day(3, 2)), 100);
        assert_eq!(u.within("a", Period::Week, day(3, 2)), 110);
        assert_eq!(u.within("a", Period::Month, day(3, 2)), 110);
        assert_eq!(u.within("a", Period::Week, day(2, 28)), 1);
        assert_eq!(u.within("b", Period::Day, day(3, 2)), 0);
    }
}
