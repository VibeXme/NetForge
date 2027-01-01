//! Ping while NetForge fills the real internet connection, without and with the pacing for games and calls.
//! cargo test -p dl-engine --test saturation -- --ignored --nocapture

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use dl_engine::{Config, Engine, Pace, Request};
use multi_nic::{Adapter, AdapterSource, System};

const SECONDS: usize = 15;

async fn ping(a: &Adapter) -> Option<f64> {
    let a = a.clone();
    tokio::task::spawn_blocking(move || System.ping(&a, Ipv4Addr::new(1, 1, 1, 1), Duration::from_millis(900))).await.unwrap().map(|t| t.as_secs_f64() * 1000.0)
}

/// Median, 95th percentile and worst ping, lost pings, and the speed in MB/s.
async fn watch(engine: &Engine, all: &[Adapter], paced: bool) -> (f64, f64, f64, usize, f64) {
    let mut paces: HashMap<&str, Pace> = HashMap::new();
    let (mut pings, mut lost, mut speed) = (vec![], 0, 0.0);
    for s in 0..SECONDS {
        let mut now = vec![];
        for _ in 0..5 {
            let p = ping(&all[0]).await;
            now.push(p);
            tokio::time::sleep(Duration::from_millis(180)).await;
        }
        let list = engine.list().await;
        let rate = |id: &str| list.iter().filter_map(|v| v.speeds.get(id)).sum::<u64>() as f64 / 8.0;
        for a in all {
            let cap = paces.entry(&a.id).or_default().update(now[4], rate(&a.id), paced);
            engine.pace(&a.id, cap);
        }
        // The first seconds are for getting up to speed.
        if s >= 4 {
            speed += all.iter().map(|a| rate(&a.id)).sum::<f64>() / 1e6 / (SECONDS - 4) as f64;
            lost += now.iter().filter(|p| p.is_none()).count();
            pings.extend(now.into_iter().flatten());
        }
    }
    pings.sort_by(f64::total_cmp);
    let at = |part: f64| pings.get(((pings.len() as f64 - 1.0) * part) as usize).copied().unwrap_or(f64::INFINITY);
    (at(0.5), at(0.95), at(1.0), lost, speed)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "loads a few hundred MB over the real internet connection"]
async fn ping_stays_low_during_downloads() {
    let all: Vec<Adapter> = System.list().unwrap().into_iter().filter(|a| a.is_online() && a.kind != multi_nic::Kind::Virtual).collect();
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(Arc::new(System), &dir.path().join("d.db"), dir.path(), Config::default()).await.unwrap();
    let idle = watch(&engine, &all, false).await;
    // Several big files from a server that is near everyone.
    for f in ["windows-amd64.zip", "linux-amd64.tar.gz", "darwin-arm64.tar.gz", "linux-arm64.tar.gz", "windows-arm64.zip", "darwin-amd64.tar.gz", "linux-386.tar.gz", "freebsd-amd64.tar.gz"] {
        engine.add(Request { url: format!("https://dl.google.com/go/go1.25.0.{f}"), ..Default::default() }).await.unwrap();
    }
    let full = watch(&engine, &all, false).await;
    let paced = watch(&engine, &all, true).await;
    for (name, r) in [("idle", idle), ("download", full), ("paced", paced)] {
        println!("{name:>8}: ping {:.0} ms, 95% under {:.0} ms, worst {:.0} ms, {} lost, {:.1} MB/s", r.0, r.1, r.2, r.3, r.4);
    }
    println!("{:?}", engine.list().await.iter().map(|v| (v.state, v.done / 1_000_000, &v.error)).collect::<Vec<_>>());
    engine.close().await.unwrap();
    assert!(paced.4 > 0.1 && paced.0 < idle.0 + 25.0 && paced.3 <= idle.3 + 1);
}
