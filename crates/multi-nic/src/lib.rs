//! Finds network adapters, measures them, and opens connections that really use the chosen one.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use serde::Serialize;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::{TcpSocket, TcpStream};

mod health;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::System;
pub use health::{Health, Pings, best};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Ethernet,
    Wifi,
    Virtual,
    Other,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Adapter {
    /// Stays the same across restarts, unlike `index`.
    pub id: String,
    pub name: String,
    pub index: u32,
    pub kind: Kind,
    pub ipv4: Vec<Ipv4Addr>,
    pub ipv6: Vec<Ipv6Addr>,
    pub gateway: Option<IpAddr>,
    pub link_bps: u64,
    #[serde(skip)]
    pub rx_bytes: u64,
    #[serde(skip)]
    pub tx_bytes: u64,
}

impl Adapter {
    /// Without a gateway it can't reach the internet, as with most virtual adapters.
    pub fn is_online(&self) -> bool {
        self.gateway.is_some() && !(self.ipv4.is_empty() && self.ipv6.is_empty())
    }

    fn source_for(&self, to: SocketAddr) -> Option<IpAddr> {
        match to {
            SocketAddr::V4(_) => self.ipv4.first().copied().map(IpAddr::V4),
            SocketAddr::V6(_) => self.ipv6.first().copied().map(IpAddr::V6),
        }
    }
}

/// The only part of adapter handling that differs between operating systems.
pub trait AdapterSource: Send + Sync + 'static {
    /// The adapters that are up, without loopback.
    fn list(&self) -> io::Result<Vec<Adapter>>;
    /// Makes the socket use this adapter for its route, not only its address.
    fn pin(&self, socket: &Socket, adapter: &Adapter, v6: bool) -> io::Result<()>;
    /// Blocks until the answer or the timeout.
    fn ping(&self, adapter: &Adapter, to: Ipv4Addr, timeout: Duration) -> Option<Duration>;
}

/// Connects through `adapter` only. It fails rather than using another one.
pub async fn connect(source: &dyn AdapterSource, adapter: &Adapter, to: SocketAddr) -> io::Result<TcpStream> {
    let from = adapter
        .source_for(to)
        .ok_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "the adapter has no address of this kind"))?;
    let socket = Socket::new(Domain::for_address(to), Type::STREAM, Some(Protocol::TCP))?;
    socket.set_nonblocking(true)?;
    source.pin(&socket, adapter, to.is_ipv6())?;
    socket.bind(&SocketAddr::new(from, 0).into())?;
    TcpSocket::from_std_stream(socket.into()).connect(to).await
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rate {
    pub rx_bps: u64,
    pub tx_bps: u64,
}

/// Turns the adapters' ever-growing byte counters into bits per second.
#[derive(Default)]
pub struct Meter {
    last: HashMap<String, (Instant, u64, u64)>,
}

impl Meter {
    pub fn update(&mut self, adapters: &[Adapter], now: Instant) -> HashMap<String, Rate> {
        let mut next = HashMap::new();
        let mut rates = HashMap::new();
        for a in adapters {
            let rate = self.last.get(&a.id).map_or(Rate::default(), |&(then, rx, tx)| {
                let secs = now.duration_since(then).as_secs_f64();
                // Counters start again at zero when an adapter is reset.
                let bps = |new: u64, old: u64| if secs > 0.0 { (new.saturating_sub(old) as f64 * 8.0 / secs) as u64 } else { 0 };
                Rate { rx_bps: bps(a.rx_bytes, rx), tx_bps: bps(a.tx_bytes, tx) }
            });
            rates.insert(a.id.clone(), rate);
            next.insert(a.id.clone(), (now, a.rx_bytes, a.tx_bytes));
        }
        self.last = next;
        rates
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(rx: u64, tx: u64) -> Adapter {
        Adapter { id: "a".into(), name: "a".into(), index: 1, kind: Kind::Ethernet, ipv4: vec![], ipv6: vec![], gateway: None, link_bps: 0, rx_bytes: rx, tx_bytes: tx }
    }

    #[test]
    fn meter_measures_and_survives_a_reset() {
        let mut m = Meter::default();
        let t = Instant::now();
        assert_eq!(m.update(&[adapter(1000, 0)], t)["a"], Rate::default());
        assert_eq!(m.update(&[adapter(3000, 500)], t + Duration::from_secs(2))["a"], Rate { rx_bps: 8000, tx_bps: 2000 });
        assert_eq!(m.update(&[adapter(10, 0)], t + Duration::from_secs(3))["a"], Rate::default());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn never_falls_back_to_another_adapter() {
        let source = System;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let to = listener.local_addr().unwrap();
        for a in source.list().unwrap().iter().filter(|a| a.is_online()) {
            // Loopback isn't reachable from a real adapter, so a connection would mean the pin was ignored.
            let got = tokio::time::timeout(Duration::from_secs(3), connect(&source, a, to)).await;
            assert!(!matches!(got, Ok(Ok(_))), "{} reached loopback", a.name);
        }
    }
}
