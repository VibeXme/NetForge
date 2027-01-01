//! Runs the engine against a local server. Two loopback addresses stand in for two adapters.

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dl_engine::{AdapterPrefs, AppPrefs, Budget, Config, Engine, Found, Options, Period, Quality, Request, State, View};
use multi_nic::{Adapter, AdapterSource, Kind};
use sha1::Digest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const A: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
const B: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 3);

struct Fake(Mutex<Vec<Ipv4Addr>>);

impl AdapterSource for Fake {
    fn list(&self) -> io::Result<Vec<Adapter>> {
        Ok(self.0.lock().unwrap().iter().map(|ip| Adapter {
            id: ip.to_string(), name: ip.to_string(), index: 1, kind: Kind::Ethernet, ipv4: vec![*ip], ipv6: vec![],
            gateway: Some(IpAddr::V4(A)), link_bps: 1, rx_bytes: 0, tx_bytes: 0,
        }).collect())
    }
    fn pin(&self, _: &socket2::Socket, _: &Adapter, _: bool) -> io::Result<()> { Ok(()) }
    fn ping(&self, _: &Adapter, _: Ipv4Addr, _: Duration) -> Option<Duration> { None }
}

#[derive(Default)]
struct Rules {
    data: Vec<u8>,
    etag: &'static str,
    no_ranges: bool,
    no_length: bool,
    /// Bytes per second on each connection from this address.
    slow: HashMap<IpAddr, usize>,
    /// Connections still to be cut after 100 KB.
    cuts: usize,
    served: HashMap<IpAddr, usize>,
    heads: Vec<String>,
    /// Served as they are, with this content type.
    pages: HashMap<String, (&'static str, Vec<u8>)>,
}

type Shared = Arc<Mutex<Rules>>;

async fn serve(rules: Shared) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (s, peer) = l.accept().await.unwrap();
            tokio::spawn(answer(s, peer.ip(), rules.clone()));
        }
    });
    at
}

async fn answer(mut s: TcpStream, peer: IpAddr, rules: Shared) -> io::Result<()> {
    loop {
        let mut head = vec![];
        while !head.ends_with(b"\r\n\r\n") {
            head.push(s.read_u8().await?);
        }
        let head = String::from_utf8(head).unwrap().to_lowercase();
        let field = |n: &str| head.lines().find_map(|l| l.strip_prefix(&format!("{n}: ")).map(str::to_owned));
        let (text, body, rate, cut) = {
            let mut r = rules.lock().unwrap();
            r.heads.push(head.clone());
            if head.starts_with("get /moved") {
                let port = s.local_addr()?.port();
                (format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/file.bin\r\nContent-Length: 0\r\n\r\n"), vec![], None, false)
            } else if let Some((kind, body)) = r.pages.get(head[5..].split([' ', '?']).next().unwrap()) {
                (format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n", body.len()), body.clone(), r.slow.get(&peer).copied(), false)
            } else if head.starts_with("get /gone") {
                ("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into(), vec![], None, false)
            } else {
                let size = r.data.len();
                let same = field("if-range").is_none_or(|t| t == r.etag.to_lowercase());
                let range = field("range").filter(|_| !r.no_ranges && same).map(|v| {
                    let (from, to) = v.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
                    (from.parse::<usize>().unwrap(), to.parse::<usize>().unwrap() + 1)
                });
                let probing = range == Some((0, 1));
                let (line, body) = match range {
                    Some((from, _)) if from >= size => (format!("416 No\r\nContent-Range: bytes */{size}\r\nContent-Length: 0"), vec![]),
                    Some((from, to)) => (format!("206 Partial\r\nContent-Range: bytes {from}-{}/{size}\r\nContent-Length: {}", to - 1, to - from), r.data[from..to].to_vec()),
                    None if r.no_length => ("200 OK\r\nConnection: close".into(), r.data.clone()),
                    None => (format!("200 OK\r\nContent-Length: {size}"), r.data.clone()),
                };
                let cut = !probing && r.cuts > 0 && body.len() > 100_000;
                if cut { r.cuts -= 1 }
                let tag = if r.etag.is_empty() { String::new() } else { format!("ETag: {}\r\n", r.etag) };
                (format!("HTTP/1.1 {line}\r\n{tag}\r\n"), body, r.slow.get(&peer).copied(), cut)
            }
        };
        s.write_all(text.as_bytes()).await?;
        let body = if cut { &body[..100_000] } else { &body[..] };
        for part in body.chunks(rate.map_or(65536, |r| (r / 20).max(1))) {
            s.write_all(part).await?;
            *rules.lock().unwrap().served.entry(peer).or_default() += part.len();
            if rate.is_some() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        if cut || text.contains("Connection: close") {
            return s.shutdown().await;
        }
    }
}

fn bytes(n: usize) -> Vec<u8> {
    let mut x = 1u32;
    (0..n).map(|_| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x as u8 }).collect()
}

struct Rig { engine: Engine, source: Arc<Fake>, rules: Shared, at: SocketAddr, dir: tempfile::TempDir }

async fn open(source: Arc<Fake>, dir: &Path) -> Engine {
    Engine::open(source, &dir.join("list.db"), &dir.join("files"), Config { connections: 2, give_up: Duration::from_secs(4), tools: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools") }).await.unwrap()
}

async fn rig(rules: Rules) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let source = Arc::new(Fake(Mutex::new(vec![A, B])));
    let rules = Arc::new(Mutex::new(rules));
    let at = serve(rules.clone()).await;
    Rig { engine: open(source.clone(), dir.path()).await, source, rules, at, dir }
}

impl Rig {
    async fn add(&self, path: &str) -> i64 {
        self.engine.add(Request { url: format!("http://{}/{path}", self.at), headers: vec![("Cookie".into(), "me=1".into())], ..Default::default() }).await.unwrap()
    }
    fn served(&self, ip: Ipv4Addr) -> usize {
        self.rules.lock().unwrap().served.get(&ip.into()).copied().unwrap_or(0)
    }
}

async fn until(e: &Engine, id: i64, what: impl Fn(&View) -> bool) -> View {
    let start = Instant::now();
    loop {
        let v = e.list().await.into_iter().find(|v| v.id == id).unwrap();
        if what(&v) { return v; }
        assert!(start.elapsed() < Duration::from_secs(25), "stuck: {:?} {:?} {} of {:?}", v.state, v.error, v.done, v.size);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn finish(e: &Engine, id: i64, want: &[u8]) -> View {
    let v = until(e, id, |v| matches!(v.state, State::Done | State::Failed)).await;
    assert_eq!((v.state, &v.error), (State::Done, &None));
    assert!(std::fs::read(v.path.as_ref().unwrap()).unwrap() == want, "wrong bytes");
    v
}

#[tokio::test(flavor = "multi_thread")]
async fn both_adapters_share_the_work_by_speed() {
    let data = bytes(24_000_000);
    let r = rig(Rules { data: data.clone(), etag: "\"1\"", slow: [(A.into(), 1_000_000), (B.into(), 4_000_000)].into(), ..Default::default() }).await;
    let v = finish(&r.engine, r.add("file.bin").await, &data).await;
    assert!(v.path.unwrap().ends_with("file.bin"));
    let used: HashSet<_> = v.chunks.iter().filter_map(|c| c.adapter.clone()).collect();
    assert_eq!(used.len(), 2);
    assert!(r.served(B) > 2 * r.served(A), "{} {}", r.served(A), r.served(B));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_adapter_and_cut_connections_do_no_harm() {
    let data = bytes(12_000_000);
    let r = rig(Rules { data: data.clone(), etag: "\"1\"", slow: [(A.into(), 1_000_000), (B.into(), 1_500_000)].into(), cuts: 3, ..Default::default() }).await;
    let id = r.add("file.bin").await;
    until(&r.engine, id, |v| v.done > 2_000_000).await;
    *r.source.0.lock().unwrap() = vec![B];
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let before = r.served(A);
    finish(&r.engine, id, &data).await;
    assert_eq!(r.served(A), before, "the lost adapter was still used");
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_and_resume_keep_what_is_there() {
    let data = bytes(10_000_000);
    let r = rig(Rules { data: data.clone(), etag: "\"1\"", slow: [(A.into(), 1_500_000), (B.into(), 1_500_000)].into(), ..Default::default() }).await;
    let id = r.add("file.bin").await;
    until(&r.engine, id, |v| v.done > 4_000_000).await;
    r.engine.pause(id).await.unwrap();
    let sent = r.served(A) + r.served(B);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(r.served(A) + r.served(B) < sent + 1_000_000, "still loading while paused");
    r.engine.close().await.unwrap();
    let again = open(r.source.clone(), r.dir.path()).await;
    let v = until(&again, id, |_| true).await;
    assert!(v.state == State::Paused && v.done > 4_000_000);
    again.resume(id).await.unwrap();
    finish(&again, id, &data).await;
    assert!(r.served(A) + r.served(B) < 14_000_000, "it loaded too much again");
}

#[test]
fn a_crash_loses_little() {
    let data = bytes(10_000_000);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let rules = Arc::new(Mutex::new(Rules { data: data.clone(), etag: "\"1\"", slow: [(A.into(), 1_000_000), (B.into(), 1_000_000)].into(), ..Default::default() }));
    let at = server.block_on(serve(rules.clone()));
    let dir = tempfile::tempdir().unwrap();
    let source = Arc::new(Fake(Mutex::new(vec![A, B])));
    let id = rt.block_on(async {
        let e = open(source.clone(), dir.path()).await;
        let id = e.add(Request { url: format!("http://{at}/file.bin"), headers: vec![], ..Default::default() }).await.unwrap();
        until(&e, id, |v| v.done > 6_000_000).await;
        id
    });
    // Everything stops where it is, with nothing saved on the way out.
    rt.shutdown_background();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let e = open(source, dir.path()).await;
        assert!(e.list().await[0].done > 2_000_000);
        finish(&e, id, &data).await;
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_file_starts_again() {
    let r = rig(Rules { data: bytes(8_000_000), etag: "\"1\"", slow: [(A.into(), 1_500_000), (B.into(), 1_500_000)].into(), ..Default::default() }).await;
    let id = r.add("file.bin").await;
    until(&r.engine, id, |v| v.done > 3_000_000).await;
    r.engine.pause(id).await.unwrap();
    let new: Vec<u8> = bytes(8_000_000).iter().map(|b| !b).collect();
    {
        let mut rules = r.rules.lock().unwrap();
        (rules.data, rules.etag) = (new.clone(), "\"2\"");
        rules.slow.clear();
    }
    r.engine.resume(id).await.unwrap();
    finish(&r.engine, id, &new).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_without_ranges_use_one_adapter() {
    let data = bytes(3_000_000);
    for no_length in [false, true] {
        let r = rig(Rules { data: data.clone(), no_ranges: true, no_length, cuts: if no_length { 0 } else { 2 }, ..Default::default() }).await;
        let v = finish(&r.engine, r.add("file.bin").await, &data).await;
        assert!(v.size == Some(3_000_000) && v.chunks.len() == 1);
        assert!(r.served(A) < 1_000_000 || r.served(B) < 1_000_000, "both adapters loaded it");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_tail_is_hedged() {
    // At 4 KB/s, A alone would need minutes for any chunk it gets.
    let r = rig(Rules { data: bytes(6_000_000), etag: "\"1\"", slow: [(A.into(), 4_000), (B.into(), 3_000_000)].into(), ..Default::default() }).await;
    let start = Instant::now();
    finish(&r.engine, r.add("file.bin").await, &bytes(6_000_000)).await;
    assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn small_cases() {
    let r = rig(Rules { data: vec![], etag: "\"1\"", ..Default::default() }).await;
    finish(&r.engine, r.add("file.bin").await, b"").await;

    r.rules.lock().unwrap().data = b"hello".to_vec();
    let v = finish(&r.engine, r.add("moved").await, b"hello").await;
    assert!(v.path.as_ref().unwrap().ends_with("file (1).bin"), "a taken name gets a number: {:?}", v.path);
    #[cfg(windows)]
    assert!(std::fs::read_to_string(format!("{}:Zone.Identifier", v.path.unwrap().display())).unwrap().contains("ZoneId=3"));
    for h in &r.rules.lock().unwrap().heads {
        assert_eq!(h.contains("cookie: me=1"), !h.contains("host: localhost"), "the cookie went to another site, or not to its own");
    }

    let id = r.add("gone").await;
    let v = until(&r.engine, id, |v| v.state == State::Failed).await;
    assert!(v.error.unwrap().contains("404"));

    r.rules.lock().unwrap().data = bytes(4_000_000);
    r.rules.lock().unwrap().slow = [(A.into(), 100_000), (B.into(), 100_000)].into();
    let id = r.add("file.bin").await;
    let v = until(&r.engine, id, |v| v.done > 0 && v.size.is_some_and(|s| s >= v.done)).await;
    r.engine.remove(id).await.unwrap();
    assert!(!Path::new(&format!("{}.part", v.path.unwrap().display())).exists());
    assert!(r.engine.add(Request { url: "file:///c:/x".into(), headers: vec![], ..Default::default() }).await.is_err());
}

impl Rig {
    async fn with(&self, options: Options) -> i64 {
        self.engine.add(Request { url: format!("http://{}/file.bin", self.at), options, ..Default::default() }).await.unwrap()
    }
}

const LIKE_A: fn() -> Rules = || Rules { data: bytes(3_000_000), etag: "\"1\"", ..Default::default() };

#[tokio::test(flavor = "multi_thread")]
async fn the_queue_runs_a_few_at_a_time_in_order() {
    let r = rig(Rules { slow: [(A.into(), 1_500_000), (B.into(), 1_500_000)].into(), ..LIKE_A() }).await;
    r.engine.set_app_prefs(AppPrefs { running: 1, ..Default::default() }).await.unwrap();
    let ids = [r.add("file.bin").await, r.add("file.bin").await, r.add("file.bin").await];
    let states = |l: Vec<View>| l.iter().map(|v| v.state).collect::<Vec<_>>();
    assert_eq!(states(r.engine.list().await), [State::Running, State::Queued, State::Queued]);
    r.engine.pause(ids[1]).await.unwrap();
    until(&r.engine, ids[0], |v| v.state == State::Done).await;
    until(&r.engine, ids[2], |v| v.state == State::Running).await;
    assert_eq!(states(r.engine.list().await)[1], State::Paused);
    r.engine.resume(ids[1]).await.unwrap();
    assert_eq!(states(r.engine.list().await)[1], State::Queued);
    for id in ids {
        finish(&r.engine, id, &bytes(3_000_000)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn caps_hold_and_can_be_lifted() {
    // 3 MB at 1 MB/s, capped for the download, for both adapters, or by slow mode.
    for kind in 0..3 {
        let r = rig(LIKE_A()).await;
        match kind {
            0 => {}
            1 => for ip in [A, B] {
                r.engine.set_adapter_prefs(&ip.to_string(), AdapterPrefs { cap: 500_000, ..Default::default() }).await.unwrap();
            },
            _ => r.engine.set_app_prefs(AppPrefs { slow: true, slow_rate: 1_000_000, ..Default::default() }).await.unwrap(),
        }
        let start = Instant::now();
        let id = r.with(Options { cap: if kind == 0 { 1_000_000 } else { 0 }, ..Default::default() }).await;
        finish(&r.engine, id, &bytes(3_000_000)).await;
        let took = start.elapsed().as_secs_f64();
        assert!((2.2..5.0).contains(&took), "kind {kind} took {took} s");
    }
    let r = rig(LIKE_A()).await;
    let id = r.with(Options { cap: 20_000, ..Default::default() }).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let start = Instant::now();
    r.engine.set_cap(id, 0).await.unwrap();
    finish(&r.engine, id, &bytes(3_000_000)).await;
    assert!(start.elapsed() < Duration::from_secs(3), "the old cap went on");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spent_budget_stops_only_its_adapter() {
    let r = rig(Rules { data: bytes(8_000_000), slow: [(A.into(), 2_000_000), (B.into(), 1_000_000)].into(), ..LIKE_A() }).await;
    let budget = Some(Budget { period: Period::Day, bytes: 1_000_000, stop: true });
    r.engine.set_adapter_prefs(&A.to_string(), AdapterPrefs { budget, nickname: " Fibre ".into(), ..Default::default() }).await.unwrap();
    let id = r.add("file.bin").await;
    finish(&r.engine, id, &bytes(8_000_000)).await;
    let used = r.engine.used(&A.to_string(), Period::Month);
    assert!((1_000_000..5_500_000).contains(&used), "{used}");
    assert!(r.engine.set_adapter_prefs("x", AdapterPrefs { color: "red;}".into(), ..Default::default() }).await.is_err());
    r.engine.close().await.unwrap();
    let again = open(r.source.clone(), r.dir.path()).await;
    assert_eq!(again.used(&A.to_string(), Period::Day), used);
    assert_eq!(again.adapter_prefs(&A.to_string()).nickname, "Fibre");
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_make_room_for_a_game() {
    let data = bytes(12_000_000);
    let r = rig(Rules { data: data.clone(), slow: [(A.into(), 1_000_000), (B.into(), 1_000_000)].into(), ..LIKE_A() }).await;
    let id = r.add("file.bin").await;
    until(&r.engine, id, |v| v.done > 1_000_000).await;
    r.engine.reserve([A.to_string()].into());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (a, b) = (r.served(A), r.served(B));
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(r.served(A) == a && r.served(B) > b, "the game's adapter was still used");

    // Nothing else is left, for longer than a download normally waits. It must not fail.
    r.engine.reserve([A.to_string(), B.to_string()].into());
    let second = r.add("other.bin").await;
    tokio::time::sleep(Duration::from_millis(5500)).await;
    for i in [id, second] {
        let v = until(&r.engine, i, |_| true).await;
        assert_eq!((v.state, v.stage, v.error), (State::Running, Some("game"), None));
    }
    r.engine.reserve(HashSet::new());
    assert_eq!(finish(&r.engine, id, &data).await.stage, None);
    finish(&r.engine, second, &data).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn checksums() {
    let r = rig(Rules { data: b"hello".to_vec(), ..LIKE_A() }).await;
    let sum = |s: &str| Options { checksum: Some(s.into()), ..Default::default() };
    for good in ["5D41402ABC4B2A76B9719D911017C592", " sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824 "] {
        let id = r.with(sum(good)).await;
        finish(&r.engine, id, b"hello").await;
    }
    let id = r.with(sum(&"0".repeat(64))).await;
    let v = until(&r.engine, id, |v| v.state == State::Failed).await;
    assert!(v.error.unwrap().contains("checksum") && !v.path.unwrap().exists());
    assert!(r.engine.add(Request { url: "http://x/".into(), options: sum("abc"), ..Default::default() }).await.is_err());
    // Trying again loads the file again, and finds the right one this time.
    let id = r.with(sum("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")).await;
    r.rules.lock().unwrap().data = b"jello".to_vec();
    let v = until(&r.engine, id, |v| matches!(v.state, State::Failed | State::Done)).await;
    if v.state == State::Failed {
        r.rules.lock().unwrap().data = b"hello".to_vec();
        r.engine.resume(id).await.unwrap();
        finish(&r.engine, id, b"hello").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_from_phase_1_still_open() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = sqlx::sqlite::SqlitePool::connect_with(sqlx::sqlite::SqliteConnectOptions::new().filename(dir.path().join("list.db")).create_if_missing(true)).await.unwrap();
        sqlx::raw_sql("CREATE TABLE download (id INTEGER PRIMARY KEY, url TEXT NOT NULL, headers TEXT NOT NULL, state TEXT NOT NULL, error TEXT, path TEXT, size INTEGER, ranges INTEGER, etag TEXT, modified TEXT);
            INSERT INTO download (url, headers, state) VALUES ('http://x.test/a', '[]', 'paused');").execute(&db).await.unwrap();
        db.close().await;
    }
    let e = open(Arc::new(Fake(Mutex::new(vec![]))), dir.path()).await;
    let l = e.list().await;
    assert!(l.len() == 1 && l[0].state == State::Paused && l[0].options == Options::default());
}

/// Needs the real yt-dlp and ffmpeg, from scripts/fetch-tools.ps1.
#[tokio::test(flavor = "multi_thread")]
async fn videos_and_streams() {
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools");
    let made = tempfile::tempdir().unwrap();
    let ok = std::process::Command::new(tools.join("ffmpeg.exe"))
        .args(["-v", "error", "-f", "lavfi", "-i", "testsrc=s=320x240:d=4", "-f", "lavfi", "-i", "sine=d=4", "-c:v", "libx264", "-c:a", "aac", "-f", "hls", "-hls_time", "1", "clip.m3u8"])
        .current_dir(made.path()).status().unwrap();
    assert!(ok.success());
    let mut pages = HashMap::new();
    for f in std::fs::read_dir(made.path()).unwrap().flatten() {
        let name = f.file_name().into_string().unwrap();
        let kind = if name.ends_with("m3u8") { "application/vnd.apple.mpegurl" } else { "video/mp2t" };
        pages.insert(name, (kind, std::fs::read(f.path()).unwrap()));
    }
    pages.insert("page".into(), ("text/html", b"<html><title>My: film</title><video src='clip.m3u8'></video></html>".to_vec()));
    pages.insert("text".into(), ("text/html", b"<html>Nothing here</html>".to_vec()));
    let r = rig(Rules { pages, ..LIKE_A() }).await;
    let link = |p: &str| format!("http://{}/{p}", r.at);

    let Found::File { name, size } = r.engine.inspect(&link("file.bin"), vec![]).await.unwrap() else { panic!() };
    assert_eq!((name.as_str(), size), ("file.bin", Some(3_000_000)));
    assert!(r.engine.inspect(&link("text"), vec![]).await.is_err());
    let Found::Page(page) = r.engine.inspect(&link("page"), vec![]).await.unwrap() else { panic!() };
    assert!(page.title.starts_with("My: film"));
    assert!(!page.tracks.is_empty());

    for (quality, end) in [(Quality::Best, "mp4"), (Quality::Audio, "mp3")] {
        let options = Options { quality: Some(quality), title: Some(page.title.clone()), name: Some("A: film. Part 1".into()), ..Default::default() };
        let headers = [("cookie", "sid=1; b=x=y"), ("referer", "http://ref.test/a"), ("user-agent", "UA/1")].map(|(k, v)| (k.into(), v.into())).to_vec();
        let id = r.engine.add(Request { url: link("page"), options, headers }).await.unwrap();
        let v = until(&r.engine, id, |v| matches!(v.state, State::Done | State::Failed)).await;
        assert_eq!((v.state, &v.error), (State::Done, &None));
        let path = v.path.unwrap();
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), format!("A_ film. Part 1.{end}"));
        assert!(path.extension().unwrap() == end && path.metadata().unwrap().len() == v.size.unwrap(), "{path:?}");
        let probe = std::process::Command::new(tools.join("ffprobe.exe")).args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"]).arg(&path).output().unwrap();
        let seconds: f64 = String::from_utf8_lossy(&probe.stdout).trim().parse().unwrap();
        assert!((3.5..4.6).contains(&seconds), "{seconds}");
    }
    let files: Vec<_> = std::fs::read_dir(r.dir.path().join("files")).unwrap().flatten().map(|f| f.file_name()).collect();
    assert_eq!(files.len(), 2, "something was left behind: {files:?}");
    assert!(!r.rules.lock().unwrap().heads.iter().any(|h| h.contains("proxy-")), "the proxy's login went to a server");
    // The page gets what the browser would send. Its parts get the page as their Referer, as in a browser.
    for (path, words) in [("get /page", ["sid=1", "b=x=y", "http://ref.test/a", "ua/1"]), ("get /clip0.ts", ["sid=1", "b=x=y", "/page", "ua/1"])] {
        let head = r.rules.lock().unwrap().heads.iter().rfind(|h| h.starts_with(path)).unwrap().clone();
        assert!(words.iter().all(|w| head.contains(w)), "{head}");
    }
    // Every request went out through a chosen adapter, and none around it.
    assert!(r.rules.lock().unwrap().served.keys().all(|ip| *ip == IpAddr::V4(A) || *ip == IpAddr::V4(B)));

    // Removing it stops yt-dlp, which otherwise would keep its folder in use.
    r.rules.lock().unwrap().slow = [(A.into(), 5_000), (B.into(), 5_000)].into();
    let options = Options { quality: Some(Quality::Best), ..Default::default() };
    let id = r.engine.add(Request { url: link("page"), options, ..Default::default() }).await.unwrap();
    until(&r.engine, id, |v| v.done > 0).await;
    r.engine.remove(id).await.unwrap();
    assert!(!r.dir.path().join(format!("files/.netforge-{id}.part")).exists());
}

/// Hands out one file over FTP, as far as aria2 asks.
async fn ftp(data: Vec<u8>) -> SocketAddr {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            let data = data.clone();
            tokio::spawn(async move {
                let (r, mut w) = s.into_split();
                let mut lines = BufReader::new(r).lines();
                let (mut pasv, mut from) = (None, 0);
                w.write_all(b"220 hi\r\n").await?;
                while let Some(line) = lines.next_line().await? {
                    let (verb, rest) = line.split_once(' ').unwrap_or((&line, ""));
                    let say = match verb {
                        "USER" => "331 password".into(),
                        "PASS" => if rest == "secret" { "230 in".into() } else { "530 no".into() },
                        "PWD" => "257 \"/\"".into(),
                        "CWD" => "250 ok".into(),
                        "SIZE" => format!("213 {}", data.len()),
                        "MDTM" => "550 no".into(),
                        "REST" => { from = rest.parse().unwrap(); "350 ok".into() }
                        "PASV" => {
                            let d = TcpListener::bind("127.0.0.1:0").await?;
                            let port = d.local_addr()?.port();
                            pasv = Some(d);
                            format!("227 x (127,0,0,1,{},{})", port >> 8, port & 255)
                        }
                        "RETR" => {
                            w.write_all(b"150 go\r\n").await?;
                            let (mut d, _) = pasv.take().unwrap().accept().await?;
                            let _ = d.write_all(&data[from..]).await;
                            "226 done".into()
                        }
                        _ => "200 ok".to_string(),
                    };
                    w.write_all(format!("{say}\r\n").as_bytes()).await?;
                }
                io::Result::Ok(())
            });
        }
    });
    at
}

/// Needs the real aria2, which also plays the other side here.
#[tokio::test(flavor = "multi_thread")]
async fn torrents_magnets_and_ftp() {
    let made = tempfile::tempdir().unwrap();
    let data = bytes(3_000_000);
    std::fs::create_dir_all(made.path().join("Set/sub")).unwrap();
    std::fs::write(made.path().join("Set/a.bin"), &data[..1_000_000]).unwrap();
    std::fs::write(made.path().join("Set/sub/b.bin"), &data[1_000_000..]).unwrap();
    let r = rig(LIKE_A()).await;
    let seeder = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let text = |s: &str| [format!("{}:", s.len()).as_bytes(), s.as_bytes()].concat();
    let hashes: Vec<u8> = data.chunks(1 << 18).flat_map(sha1::Sha1::digest).collect();
    let info = [b"d5:filesl".to_vec(), b"d6:lengthi1000000e4:pathl5:a.binee".to_vec(), b"d6:lengthi2000000e4:pathl3:sub5:b.binee".to_vec(), b"e".to_vec(),
        text("name"), text("Set"), b"12:piece lengthi262144e6:pieces".to_vec(), format!("{}:", hashes.len()).into(), hashes, b"e".to_vec()].concat();
    let tracker = format!("http://{}/announce", r.at);
    let torrent = [b"d".to_vec(), text("announce"), text(&tracker), text("info"), info.clone(), b"e".to_vec()].concat();
    let peer = [&[127, 0, 0, 1][..], &seeder.to_be_bytes()].concat();
    let peers = [b"d8:intervali60e5:peers6:".to_vec(), peer, b"e".to_vec()].concat();
    {
        let mut rules = r.rules.lock().unwrap();
        rules.pages.insert("announce".into(), ("text/plain", peers));
        rules.pages.insert("set.torrent".into(), ("application/x-bittorrent", torrent.clone()));
    }
    let file = made.path().join("Set.torrent");
    std::fs::write(&file, &torrent).unwrap();
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools");
    let _seeder = tokio::process::Command::new(tools.join("aria2c.exe"))
        .args(["--no-conf", "--quiet", "--seed-ratio=0.0", "--check-integrity=true", "--enable-dht=false", "--interface=127.0.0.1", "--max-overall-upload-limit=1500K"])
        .arg(format!("--listen-port={seeder}")).arg("--dir").arg(made.path()).arg(&file).kill_on_drop(true).spawn().unwrap();

    let whole = |v: &View| {
        let p = v.path.as_ref().unwrap();
        assert_eq!([std::fs::read(p.join("a.bin")).unwrap(), std::fs::read(p.join("sub/b.bin")).unwrap()].concat(), data, "wrong bytes");
        assert_eq!((v.size, v.done), (Some(3_000_000), 3_000_000));
    };
    let add = async |url: String| r.engine.add(Request { url, ..Default::default() }).await.unwrap();
    let ended = |v: &View| matches!(v.state, State::Done | State::Failed);

    // A link to a torrent file, paused on the way.
    let id = add(format!("http://{}/Set.torrent", r.at)).await;
    until(&r.engine, id, |v| v.size == Some(3_000_000) && v.done > 300_000).await;
    r.engine.pause(id).await.unwrap();
    assert!(r.engine.list().await[0].done < 3_000_000, "it ended before the pause");
    r.engine.resume(id).await.unwrap();
    let v = until(&r.engine, id, ended).await;
    assert_eq!((v.state, &v.error, v.name.as_str()), (State::Done, &None, "Set"));
    whole(&v);

    // A file on this PC, then a magnet link, which beside it needs another name.
    let id = add(format!("\"{}\"", file.display())).await;
    let v = until(&r.engine, id, ended).await;
    assert_eq!((v.state, &v.error), (State::Done, &None));
    whole(&v);
    let hash = sha1::Sha1::digest(&info).iter().map(|b| format!("{b:02x}")).collect::<String>();
    let id = add(format!("magnet:?xt=urn:btih:{hash}&dn=My%20set&tr={}", tracker.replace(':', "%3A").replace('/', "%2F"))).await;
    assert_eq!(r.engine.list().await.last().unwrap().name, "My set");
    let v = until(&r.engine, id, ended).await;
    assert_eq!((v.state, &v.error), (State::Done, &None));
    whole(&v);

    let at = ftp(data.clone()).await;
    let id = add(format!("ftp://me:secret@{at}/some%20file.bin")).await;
    assert_eq!(finish(&r.engine, id, &data).await.name, "some file.bin");
    let id = add(format!("ftp://me:wrong@{at}/x.bin")).await;
    assert_eq!(until(&r.engine, id, ended).await.state, State::Failed);
    r.engine.remove(id).await.unwrap();

    let mut names: Vec<_> = std::fs::read_dir(r.dir.path().join("files")).unwrap().flatten().map(|f| f.file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["Set", "Set (1)", "Set (2)", "some file.bin"], "something was left behind");
}

#[tokio::test(flavor = "multi_thread")]
async fn web_folders_keep_their_shape() {
    let page = |links: &str| ("text/html", format!("<html><title>Index of /pub</title><a href=\"../\">up</a>{links}</html>").into_bytes());
    let pages = [
        ("pub/".into(), page("<a href=\"a.txt\">a</a><a href=\"sub/\">s</a>")), ("pub/sub/".into(), page("<a href=\"b%20c.txt\">b</a>")),
        ("pub/a.txt".into(), ("text/plain", b"one".to_vec())), ("pub/sub/b%20c.txt".into(), ("text/plain", b"two".to_vec())),
        ("shop/".into(), ("text/html", b"<title>Shop</title><a href=\"x.zip\">x</a>".to_vec())),
    ].into();
    let r = rig(Rules { pages, ..LIKE_A() }).await;
    let Some(Found::Folder { name, files }) = r.engine.folder(&format!("http://{}/pub/", r.at), vec![]).await.unwrap() else { panic!() };
    assert_eq!((name.as_str(), files.len()), ("pub", 2));
    assert!(r.engine.folder(&format!("http://{}/shop/", r.at), vec![]).await.unwrap().is_none());
    assert_eq!(r.engine.add_folder(files, vec![]).await.unwrap(), 2);
    for v in r.engine.list().await {
        until(&r.engine, v.id, |v| v.state == State::Done).await;
    }
    let at = r.dir.path().join("files/pub");
    assert_eq!((std::fs::read(at.join("a.txt")).unwrap(), std::fs::read(at.join("sub/b c.txt")).unwrap()), (b"one".to_vec(), b"two".to_vec()));
}

#[tokio::test(flavor = "multi_thread")]
async fn takes_over_only_what_it_can_load() {
    let pages = [("text".into(), ("text/html", b"<html>Log in</html>".to_vec()))].into();
    let r = rig(Rules { pages, ..LIKE_A() }).await;
    let link = |p: &str| format!("http://{}/{p}", r.at);
    let check = |p: &str, size| { let l = link(p); let e = &r.engine; async move { e.same_file(&l, vec![], size).await.is_ok() } };
    assert!(check("file.bin", Some(3_000_000)).await && check("file.bin", None).await);
    assert!(!check("file.bin", Some(5)).await && !check("text", None).await && !check("gone", None).await);
    let id = r.with(Options { name: Some("..\\my: file.bin".into()), ..Default::default() }).await;
    finish(&r.engine, id, &bytes(3_000_000)).await;
    assert!(r.engine.list().await[0].name == "my_ file.bin");
}
