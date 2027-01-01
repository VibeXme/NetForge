//! Makes Windows prefer one adapter for everything that has no rule, by the numbers it already uses for that.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIpForwardTable2, GetIpInterfaceEntry, InitializeIpInterfaceEntry, MIB_IPFORWARD_TABLE2, MIB_IPINTERFACE_ROW, SetIpInterfaceEntry};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};

/// The preferred adapter, and the other real ones. Programs like VPNs keep their own place.
pub type Choice = (u32, Vec<u32>);

/// What Windows had before us.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Old {
    luid: u64,
    v6: bool,
    metric: u32,
    automatic: bool,
}

pub struct Metrics {
    /// Survives a crash, so that the old numbers can always come back.
    file: PathBuf,
    old: Vec<Old>,
    now: Option<Choice>,
}

fn ok(code: u32) -> io::Result<()> {
    if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
}

fn row(v6: bool, luid: u64, index: u32) -> io::Result<MIB_IPINTERFACE_ROW> {
    unsafe {
        let mut row: MIB_IPINTERFACE_ROW = std::mem::zeroed();
        InitializeIpInterfaceEntry(&mut row);
        row.Family = if v6 { AF_INET6 } else { AF_INET };
        row.InterfaceLuid.Value = luid;
        row.InterfaceIndex = index;
        ok(GetIpInterfaceEntry(&mut row))?;
        // Windows refuses its own answer otherwise.
        row.SitePrefixLength = 0;
        Ok(row)
    }
}

/// Adapter, and the cost of its way to the internet without the adapter's own part.
fn ways(v6: bool) -> io::Result<Vec<(u32, u32)>> {
    unsafe {
        let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
        let code = GetIpForwardTable2(if v6 { AF_INET6 } else { AF_INET }, &mut table);
        if code != 0 {
            return if code == 1168 { Ok(vec![]) } else { Err(io::Error::from_raw_os_error(code as i32)) }; // ERROR_NOT_FOUND
        }
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        let out = rows.iter().filter(|r| r.DestinationPrefix.PrefixLength == 0).map(|r| (r.InterfaceIndex, r.Metric)).collect();
        FreeMibTable(table as _);
        Ok(out)
    }
}

/// The adapter's new number, if it needs one. `ways` has the cost of each way, and the adapter's part of it.
fn needed(choice: &Choice, ways: &[(u32, u32, u32)]) -> Result<Option<u32>, &'static str> {
    let best = |ours: bool| ways.iter().filter(|w| if ours { w.0 == choice.0 } else { choice.1.contains(&w.0) }).min_by_key(|w| w.1 + w.2);
    let (Some(ours), Some(other)) = (best(true), best(false)) else { return Ok(None) };
    let limit = other.1 + other.2;
    if ours.1 + ours.2 < limit {
        return Ok(None);
    }
    // Some distance, as Windows changes the other's number with its speed.
    let metric = limit.saturating_sub(ours.1 + 1).min(10);
    if metric == 0 { Err("another connection has the highest priority in Windows' own settings") } else { Ok(Some(metric)) }
}

impl Metrics {
    pub fn open(file: PathBuf) -> io::Result<Self> {
        let old = match std::fs::read(&file) {
            Ok(text) => serde_json::from_slice(&text).unwrap_or_default(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(e),
        };
        let mut m = Metrics { file, old, now: None };
        m.restore()?;
        Ok(m)
    }

    pub fn prefer(&mut self, choice: Option<&Choice>) -> io::Result<()> {
        if self.now.as_ref() == choice {
            return Ok(());
        }
        self.restore()?;
        if let Some(choice) = choice {
            for v6 in [false, true] {
                let all: Vec<_> = ways(v6)?.into_iter().filter_map(|(i, cost)| Some((i, cost, row(v6, 0, i).ok()?.Metric))).collect();
                let Some(metric) = needed(choice, &all).map_err(io::Error::other)? else { continue };
                let mut row = row(v6, 0, choice.0)?;
                self.old.push(Old { luid: unsafe { row.InterfaceLuid.Value }, v6, metric: row.Metric, automatic: row.UseAutomaticMetric != 0 });
                std::fs::write(&self.file, serde_json::to_vec(&self.old)?)?;
                (row.UseAutomaticMetric, row.Metric) = (0, metric);
                ok(unsafe { SetIpInterfaceEntry(&mut row) })?;
            }
        }
        self.now = choice.cloned();
        Ok(())
    }

    fn restore(&mut self) -> io::Result<()> {
        self.now = None;
        while let Some(old) = self.old.last() {
            // An adapter that is gone took its number with it.
            if let Ok(mut row) = row(old.v6, old.luid, 0) {
                (row.UseAutomaticMetric, row.Metric) = (old.automatic as _, old.metric);
                ok(unsafe { SetIpInterfaceEntry(&mut row) })?;
            }
            self.old.pop();
        }
        remove(&self.file)
    }
}

impl Drop for Metrics {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

pub(crate) fn remove(file: &Path) -> io::Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_without_passing_vpns() {
        let choice = (1, vec![2]);
        assert_eq!(needed(&choice, &[(1, 0, 35), (2, 0, 35)]), Ok(Some(10)));
        assert_eq!(needed(&choice, &[(1, 0, 25), (2, 0, 35)]), Ok(None));
        assert_eq!(needed(&choice, &[(1, 5, 35), (2, 0, 8)]), Ok(Some(2)));
        assert!(needed(&choice, &[(1, 5, 35), (2, 0, 5)]).is_err());
        // Neither alone nor beside a VPN is there anything to do.
        assert_eq!(needed(&choice, &[(1, 0, 35), (9, 0, 1)]), Ok(None));
        assert!(ways(false).is_ok() && ways(true).is_ok());
    }
}
