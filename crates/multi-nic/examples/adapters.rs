//! Prints every adapter with two seconds of live speed.
use multi_nic::{AdapterSource, Meter, System};
use std::time::{Duration, Instant};

fn main() -> std::io::Result<()> {
    let mut meter = Meter::default();
    meter.update(&System.list()?, Instant::now());
    std::thread::sleep(Duration::from_secs(2));
    let list = System.list()?;
    let rates = meter.update(&list, Instant::now());
    for a in &list {
        let rtt = a.is_online().then(|| System.ping(a, [1, 1, 1, 1].into(), Duration::from_secs(1))).flatten();
        println!("{} #{} {:?} v4={:?} v6={} gw={:?} link={}M rx={} tx={} bps rtt={:?}", a.name, a.index, a.kind, a.ipv4, a.ipv6.len(), a.gateway, a.link_bps / 1_000_000, rates[&a.id].rx_bps, rates[&a.id].tx_bps, rtt);
    }
    Ok(())
}
