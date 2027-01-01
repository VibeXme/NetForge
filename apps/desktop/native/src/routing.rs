//! App Routing, as seen from the window: talks to the service, and keeps downloads off a game's adapter.

use std::collections::{HashMap, HashSet};
use std::io::{self, ErrorKind};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use multi_nic::{AdapterSource, System};
use net_router::core::Status;
use net_router::link::{Answer as Reply, Ask, PIPE, ask};
use net_router::probe::Probe;
use net_router::programs;
use net_router::rules::{Config, Tier};
use net_router::setup;
use net_router::traffic::Flow;

use crate::{Answer, App, text};

/// What the watcher finds out for the rest of the app.
#[derive(Default)]
pub struct Shared {
    /// The page with all programs is open.
    pub watched: AtomicBool,
    /// Adapters that a running game or call uses, while quality of service is on.
    pub busy: Mutex<HashSet<String>>,
    /// What programs in the upper tiers, and in the background, send over each adapter, in bits per second.
    pub sent: Mutex<HashMap<String, (u64, u64)>>,
}

#[derive(Clone, PartialEq)]
pub struct RuleView {
    pub status: Status,
    pub running: bool,
    pub anti_cheat: Option<&'static str>,
}

#[derive(Clone, PartialEq)]
pub struct Routing {
    /// "off", "stopped", "old" from another version, or "on".
    pub service: &'static str,
    /// On, and not waiting for anything.
    pub active: bool,
    pub config: Config,
    pub rules: Vec<RuleView>,
    /// Adapters that a running game has for itself.
    pub reserved: HashSet<String>,
    pub busy: HashSet<String>,
    pub problem: Option<String>,
}

fn look() -> Routing {
    let nothing = |service, problem| Routing { service, active: false, config: Config::default(), rules: vec![], reserved: HashSet::new(), busy: HashSet::new(), problem };
    match ask(PIPE, &Ask::Status) {
        Ok(reply) => show(reply),
        Err(e) if e.kind() == ErrorKind::NotFound => nothing(if setup::installed() { "stopped" } else { "off" }, None),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => nothing("stopped", Some("Another Windows user turned on App Routing on this PC.".into())),
        Err(e) => nothing("stopped", Some(text(e))),
    }
}

fn show(reply: Reply) -> Routing {
    let paths: Vec<&str> = reply.rules.iter().flat_map(|s| s.programs.iter().map(String::as_str)).collect();
    let running: HashSet<String> = programs::active(&paths).into_iter().map(str::to_owned).collect();
    let runs = |s: &Status| s.programs.iter().any(|p| running.contains(p));
    let reserved = reply.rules.iter().filter(|s| reply.active && s.rule.game && runs(s)).filter_map(|s| s.target.clone()).collect();
    let important = reply.rules.iter().filter(|s| reply.active && reply.config.qos && s.effective.is_some_and(|t| t <= Tier::Game) && runs(s));
    // Without an adapter of its own, a program uses the one that Windows prefers.
    let preferred = || System.list().ok()?.into_iter().find(|a| a.is_online()).map(|a| a.id);
    let busy = important.filter_map(|s| s.target.clone().or_else(preferred)).collect();
    let view = |status: Status| RuleView { running: runs(&status), anti_cheat: programs::anti_cheat(&status.rule.exe), status };
    let problem = reply.error.clone().or_else(|| (!reply.problems.is_empty()).then(|| reply.problems.join(". ")));
    Routing {
        service: if reply.version == env!("CARGO_PKG_VERSION") { "on" } else { "old" },
        active: reply.active, config: reply.config, rules: reply.rules.into_iter().map(view).collect(), reserved, busy, problem,
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Answer<T> {
    tokio::task::spawn_blocking(work).await.map_err(text)
}

pub async fn now() -> Answer<Routing> {
    blocking(look).await
}

async fn tell(what: Ask) -> Answer<Reply> {
    let reply = blocking(move || ask(PIPE, &what)).await?.map_err(text)?;
    match reply.error {
        Some(e) => Err(e),
        None => Ok(reply),
    }
}

pub async fn set(config: Config) -> Answer<Routing> {
    let reply = tell(Ask::Set { config }).await?;
    blocking(move || show(reply)).await
}

pub async fn probe(adapter: String) -> Answer<Probe> {
    tell(Ask::Probe { adapter }).await?.probe.ok_or_else(|| "The service gave no result.".into())
}

async fn change(arguments: String, done: fn(&io::Result<Reply>) -> bool) -> Answer<Routing> {
    blocking(move || {
        let exe = std::env::current_exe().map_err(text)?.with_file_name("netforge-router.exe");
        setup::elevate(&exe, &arguments).map_err(|e| if e.raw_os_error() == Some(1223) { "Windows didn't get permission, so nothing has changed.".into() } else { text(e) })?;
        // The pipe opens a moment after the service has started.
        for _ in 0..30 {
            if done(&ask(PIPE, &Ask::Status)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(look())
    }).await?
}

pub async fn install() -> Answer<Routing> {
    change(format!("install {}", setup::user().map_err(text)?), Result::is_ok).await
}

pub async fn uninstall() -> Answer<Routing> {
    change("uninstall".into(), Result::is_err).await
}

/// The program that was in front before NetForge.
pub async fn front_program() -> Answer<Option<String>> {
    blocking(|| programs::front(&setup::windows())).await
}

/// 32 by 32 dots of red, green, blue and opacity, or nothing.
pub async fn icon(path: String) -> Option<Vec<u8>> {
    // Only for this PC's own files, as opening a network path would sign in there.
    let local = path.as_bytes().get(1) == Some(&b':');
    blocking(move || local.then(|| programs::icon(&path)).flatten()).await.ok().flatten()
}

#[derive(Clone)]
pub struct Seen {
    pub path: String,
    /// Has a window, so the user probably knows it.
    pub window: bool,
    pub pid: u32,
    pub sockets: u32,
    pub rx: u64,
    pub tx: u64,
}

type Totals = HashMap<(u32, IpAddr), (u64, u64)>;

/// Bits per second since the last look, for each program and address.
#[derive(Default)]
struct Meter {
    last: Option<(Instant, Totals)>,
}

impl Meter {
    fn update(&mut self, flows: &[Flow], now: Instant) -> Vec<(u64, u64)> {
        let all: Totals = flows.iter().map(|f| ((f.pid, f.local), (f.rx, f.tx))).collect();
        let secs = self.last.as_ref().map(|l| now.duration_since(l.0).as_secs_f64());
        let rate = |f: &Flow| {
            let (Some(secs), Some((_, last))) = (secs.filter(|s| *s > 0.0), &self.last) else { return (0, 0) };
            let old = last.get(&(f.pid, f.local)).copied().unwrap_or_default();
            // Counting starts again at zero after a break.
            let bps = |new: u64, old: u64| (new.saturating_sub(old) as f64 * 8.0 / secs) as u64;
            (bps(f.rx, old.0), bps(f.tx, old.1))
        };
        let out = flows.iter().map(rate).collect();
        self.last = Some((now, all));
        out
    }
}

/// What each program with a connection does now. Windows' own programs can't have rules, so they aren't here.
fn seen(flows: &[Flow], rates: &[(u64, u64)]) -> Vec<Seen> {
    let mut all: HashMap<String, Seen> = HashMap::new();
    let sockets = programs::sockets();
    for p in programs::running(&setup::windows()) {
        let open = p.pids.iter().filter_map(|id| sockets.get(id)).sum();
        all.insert(p.path.to_lowercase(), Seen { path: p.path, window: p.window, pid: p.pids[0], sockets: open, rx: 0, tx: 0 });
    }
    for (f, (rx, tx)) in flows.iter().zip(rates) {
        if let Some(s) = f.path.as_ref().and_then(|p| all.get_mut(&p.to_lowercase())) {
            (s.rx, s.tx) = (s.rx + rx, s.tx + tx);
        }
    }
    let mut out: Vec<_> = all.into_values().filter(|s| s.sockets > 0 || s.window).collect();
    let name = |s: &Seen| s.path.rsplit('\\').next().unwrap_or_default().to_lowercase();
    out.sort_by_cached_key(|s| (!s.window, name(s), s.path.clone()));
    out
}

/// What the upper tiers and the background send over each adapter.
fn sent(now: &Routing, flows: &[Flow], rates: &[(u64, u64)]) -> HashMap<String, (u64, u64)> {
    let tiers: HashMap<String, Tier> = now.rules.iter().flat_map(|r| r.status.programs.iter().map(|p| (p.to_lowercase(), r.status.effective.unwrap_or(Tier::Normal)))).collect();
    let adapters = System.list().unwrap_or_default();
    let mut out: HashMap<String, (u64, u64)> = HashMap::new();
    for (f, (_, tx)) in flows.iter().zip(rates) {
        let Some(path) = f.path.as_ref().map(|p| p.to_lowercase()) else { continue };
        let tier = if path.ends_with("\\netforge-desktop.exe") { Tier::Bulk } else { tiers.get(&path).copied().unwrap_or(Tier::Normal) };
        let Some(a) = adapters.iter().find(|a| a.ipv4.iter().any(|i| f.local == *i) || a.ipv6.iter().any(|i| f.local == *i)) else { continue };
        let at = out.entry(a.id.clone()).or_default();
        match tier {
            Tier::Voice | Tier::Game => at.0 += tx,
            Tier::Bulk => at.1 += tx,
            Tier::Normal => {}
        }
    }
    out
}

/// NetForge closes, so the service shouldn't wait for it.
pub fn bye() {
    let _ = ask(PIPE, &Ask::Bye);
}

/// Keeps the window and the engine in step with the service, and tells the service that NetForge is open.
pub fn start(app: Arc<App>) {
    std::thread::spawn(move || {
        let mut last = None;
        let mut meter = Meter::default();
        let mut now = look();
        for round in 0..=u64::MAX {
            if round % 2 == 0 {
                now = look();
                app.engine.reserve(now.reserved.clone());
                *app.routing.busy.lock().unwrap() = now.busy.clone();
                if last.as_ref() != Some(&now) {
                    let new = Arc::new(now.clone());
                    app.post.tell(move |g| g.routing = Some(new));
                    last = Some(now.clone());
                }
            }
            let watched = app.routing.watched.load(Ordering::Relaxed);
            let counted = now.service == "on" && (watched || (now.active && now.config.qos));
            let flows = if counted { ask(PIPE, &Ask::Traffic).map(|r| r.traffic).unwrap_or_default() } else { vec![] };
            let rates = meter.update(&flows, Instant::now());
            *app.routing.sent.lock().unwrap() = if now.config.qos { sent(&now, &flows, &rates) } else { HashMap::new() };
            if watched {
                let all = Arc::new(seen(&flows, &rates));
                app.post.tell(move |g| g.programs = all);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_from_totals() {
        let flow = |rx, tx| [Flow { pid: 1, path: None, local: [10, 0, 0, 2].into(), rx, tx }];
        let (mut m, t) = (Meter::default(), Instant::now());
        assert_eq!(m.update(&flow(5000, 0), t), [(0, 0)]);
        assert_eq!(m.update(&flow(7000, 500), t + Duration::from_secs(2)), [(8000, 2000)]);
        assert_eq!(m.update(&flow(10, 0), t + Duration::from_secs(3)), [(0, 0)]);
    }
}
