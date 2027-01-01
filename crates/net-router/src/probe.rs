//! Finds out whether marked packets get through: to the router, and beyond it.
//! Every router that a packet dies at sends its header back, which shows the mark as it arrived there.

use std::io;
use std::mem::MaybeUninit;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant};

use multi_nic::{Adapter, AdapterSource, System};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};

use crate::rules::Tier;

const FAR: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
const HOPS: u8 = 8;
const ROUNDS: usize = 25;
/// The first has no mark, as the measure for the others.
const TIERS: [Tier; 3] = [Tier::Normal, Tier::Voice, Tier::Game];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fate {
    Preserved,
    Stripped,
    /// Nobody there tells.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Probe {
    pub lan: Fate,
    pub wan: Fate,
    /// How many routers away the mark was gone.
    pub lost_at: Option<u8>,
    /// Marked packets get lost clearly more often than others.
    pub drops: bool,
    /// Marked packets take clearly longer than others.
    pub slow: bool,
    /// Answers out of `sent` and the usual time in ms, without and with a mark.
    pub sent: usize,
    pub plain: (usize, Option<f64>),
    pub marked: (usize, Option<f64>),
}

fn sum(data: &[u8]) -> u16 {
    let mut s: u32 = data.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]) as u32).sum();
    while s > 0xffff {
        s = (s & 0xffff) + (s >> 16);
    }
    !(s as u16)
}

fn packet(from: Ipv4Addr, to: Ipv4Addr, dscp: u8, ttl: u8, id: u16, n: u16) -> Vec<u8> {
    let mut icmp = [&[8, 0, 0, 0][..], &id.to_be_bytes(), &n.to_be_bytes(), &[0; 16]].concat();
    let check = sum(&icmp);
    icmp[2..4].copy_from_slice(&check.to_be_bytes());
    let len = (20 + icmp.len()) as u16;
    // The lowest two bits of the second byte belong to congestion control and stay clear.
    let mut ip = [&[0x45, dscp << 2][..], &len.to_be_bytes(), &n.to_be_bytes(), &[0, 0, ttl, 1, 0, 0], &from.octets(), &to.octets()].concat();
    let check = sum(&ip);
    ip[10..12].copy_from_slice(&check.to_be_bytes());
    [ip, icmp].concat()
}

#[derive(Debug, PartialEq)]
enum Heard {
    Answer(u16),
    /// A router sent the packet back, with the mark it had there.
    Died(u16, u8),
}

fn hear(data: &[u8], id: u16) -> Option<Heard> {
    let body = |d: &[u8]| Some((*d.get(1)?, d.get((*d.first()? & 15) as usize * 4..)?.to_vec()));
    let number = |icmp: &[u8]| (icmp.get(4..6)? == id.to_be_bytes()).then_some(u16::from_be_bytes(icmp.get(6..8)?.try_into().unwrap()));
    let (_, icmp) = body(data)?;
    match icmp.first()? {
        0 => Some(Heard::Answer(number(&icmp)?)),
        11 => {
            let (tos, inner) = body(icmp.get(8..)?)?;
            Some(Heard::Died(number(&inner)?, tos >> 2))
        }
        _ => None,
    }
}

/// Blocks for about four seconds. Needs administrator rights.
pub fn probe(adapter: &Adapter) -> io::Result<Probe> {
    let from = *adapter.ipv4.first().ok_or_else(|| io::Error::other("this connection has no IPv4 address"))?;
    let socket = Socket::new(Domain::IPV4, Type::RAW, Some(Protocol::ICMPV4))?;
    System.pin(&socket, adapter, false)?;
    socket.bind(&SocketAddr::from((from, 0)).into())?;
    socket.set_header_included_v4(true)?;
    // Also the answers from routers on the way, which Windows would keep back. 3: RCVALL_IPLEVEL, which leaves the network card as it is.
    let all = 3u32;
    let mut got = 0;
    let code = unsafe {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{SIO_RCVALL, WSAIoctl};
        WSAIoctl(socket.as_raw_socket() as _, SIO_RCVALL, &all as *const _ as _, 4, std::ptr::null_mut(), 0, &mut got, std::ptr::null_mut(), None)
    };
    if code != 0 {
        return Err(io::Error::last_os_error());
    }
    let _ear = crate::wfp::Ear::open()?;
    // Routers tell connections of two adapters apart by this number.
    let id = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as u16;
    let mut times = vec![];
    let mut answers = vec![];
    let mut buffer = [MaybeUninit::<u8>::uninit(); 2048];
    let mut listen = |times: &[Instant], answers: &mut Vec<(u16, Duration, Option<u8>)>, until: Instant| -> io::Result<()> {
        while let Some(left) = until.checked_duration_since(Instant::now()).filter(|l| !l.is_zero()) {
            socket.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
            let Ok((len, _)) = socket.recv_from(&mut buffer) else { continue };
            // SAFETY: Windows has filled this much.
            let data = unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const u8, len) };
            let (n, mark) = match hear(data, id) {
                Some(Heard::Answer(n)) => (n, None),
                Some(Heard::Died(n, mark)) => (n, Some(mark)),
                None => continue,
            };
            if let Some(sent) = times.get(n as usize) {
                answers.push((n, sent.elapsed(), mark));
            }
        }
        Ok(())
    };
    let hops = (1..=HOPS).flat_map(|ttl| TIERS.map(|t| (t, ttl)));
    let plan: Vec<(Tier, u8)> = hops.chain((0..ROUNDS).flat_map(|_| TIERS.map(|t| (t, 64)))).collect();
    for (n, (tier, ttl)) in plan.iter().enumerate() {
        times.push(Instant::now());
        socket.send_to(&packet(from, FAR, tier.dscp(), *ttl, id, n as u16), &SocketAddrV4::new(FAR, 0).into())?;
        listen(&times, &mut answers, Instant::now() + Duration::from_millis(20))?;
    }
    listen(&times, &mut answers, Instant::now() + Duration::from_millis(1500))?;
    Ok(judge(&plan, &answers))
}

fn judge(plan: &[(Tier, u8)], answers: &[(u16, Duration, Option<u8>)]) -> Probe {
    let fate = |hops: std::ops::RangeInclusive<u8>| {
        let seen = answers.iter().filter_map(|a| Some((plan[a.0 as usize], a.2?))).filter(|((t, ttl), _)| *t != Tier::Normal && hops.contains(ttl));
        // The farthest one has seen what all before it did.
        let last = seen.clone().map(|((_, ttl), _)| ttl).max();
        let mut last = seen.filter(|((_, ttl), _)| Some(*ttl) == last).peekable();
        if last.peek().is_none() { Fate::Unknown } else if last.all(|((t, _), mark)| mark == t.dscp()) { Fate::Preserved } else { Fate::Stripped }
    };
    let lost = answers.iter().filter_map(|a| Some((plan[a.0 as usize], a.2?))).filter(|((t, _), mark)| *mark != t.dscp()).map(|((_, ttl), _)| ttl);
    let leg = |tier: Tier| {
        let mut ms: Vec<f64> = answers.iter().filter(|a| a.2.is_none() && plan[a.0 as usize] == (tier, 64)).map(|a| a.1.as_secs_f64() * 1000.0).collect();
        ms.sort_by(f64::total_cmp);
        (ms.len(), ms.get(ms.len() / 2).copied())
    };
    let plain = leg(Tier::Normal);
    let others = [leg(Tier::Voice), leg(Tier::Game)];
    // The worse of the two marks decides.
    let marked = (others[0].0.min(others[1].0), others[0].1.zip(others[1].1).map(|(a, b)| a.max(b)).or(others[0].1).or(others[1].1));
    let slow = plain.1.zip(marked.1).is_some_and(|(p, m)| m > p * 1.5 + 10.0);
    Probe { lan: fate(1..=1), wan: fate(2..=HOPS), lost_at: lost.min(), drops: marked.0 + 4 < plain.0, slow, sent: ROUNDS, plain, marked }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_and_verdicts() {
        let (a, b) = ([10, 0, 0, 2].into(), [1, 1, 1, 1].into());
        let p = packet(a, b, 46, 3, 77, 5);
        assert_eq!((p[1], p[8], sum(&p[..20]), sum(&p[20..])), (0xb8, 3, 0, 0));
        let mut answer = p.clone();
        answer[20] = 0;
        assert_eq!((hear(&answer, 77), hear(&answer, 78), hear(&p, 77), hear(&p[..25], 77)), (Some(Heard::Answer(5)), None, None, None));
        let died = [&packet(b, a, 0, 9, 1, 1)[..20], &[11, 0, 0, 0, 0, 0, 0, 0], &p[..28]].concat();
        assert_eq!(hear(&died, 77), Some(Heard::Died(5, 46)));

        let ms = Duration::from_millis;
        let mut plan = vec![(Tier::Normal, 1), (Tier::Voice, 1), (Tier::Voice, 2), (Tier::Game, 3)];
        plan.extend((0..ROUNDS).flat_map(|_| TIERS.map(|t| (t, 64))));
        let mut answers = vec![(0, ms(1), Some(0)), (1, ms(1), Some(46)), (2, ms(5), Some(46)), (3, ms(6), Some(0))];
        answers.extend((4..plan.len() as u16).map(|n| (n, ms(20), None)));
        let good = judge(&plan, &answers);
        assert_eq!(good.lost_at, Some(3));
        assert_eq!((good.lan, good.wan, good.drops, good.slow, good.plain), (Fate::Preserved, Fate::Stripped, false, false, (ROUNDS, Some(20.0))));
        answers.retain(|a| a.0 < 4 || plan[a.0 as usize].0 != Tier::Voice || a.0 > 40);
        assert!(judge(&plan, &answers).drops);
        answers.iter_mut().filter(|a| plan[a.0 as usize].0 == Tier::Game).for_each(|a| a.1 = ms(90));
        assert!(judge(&plan, &answers).slow);
        assert_eq!(judge(&plan, &[]).lan, Fate::Unknown);
    }
}
