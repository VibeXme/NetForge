//! Draws the window without opening it, and uses it with the mouse.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU32, Ordering};

use dl_engine::{Budget, ChunkView, Options, Server, View};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use net_router::core::Status;
use net_router::rules::{DEFAULT, Group, PRIORITY, Rule, Setup, State as RuleState, Tier};

use super::*;
use crate::gui::Page;
use crate::routing::{Routing, RuleView, Seen};

struct Fake;

fn adapter(id: &str, name: &str, kind: Kind, last: u8) -> Adapter {
    Adapter { id: id.into(), name: name.into(), index: 1, kind, ipv4: vec![Ipv4Addr::new(192, 168, 1, last)], ipv6: vec![], gateway: Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))), link_bps: 1_000_000_000, rx_bytes: 0, tx_bytes: 0 }
}

impl AdapterSource for Fake {
    fn list(&self) -> std::io::Result<Vec<Adapter>> {
        Ok(vec![adapter("eth", "Ethernet", Kind::Ethernet, 20), adapter("wifi", "Wi-Fi", Kind::Wifi, 31)])
    }
    fn pin(&self, _: &socket2::Socket, _: &Adapter, _: bool) -> std::io::Result<()> {
        Err(std::io::Error::other("no network in tests"))
    }
    fn ping(&self, _: &Adapter, _: Ipv4Addr, _: Duration) -> Option<Duration> {
        None
    }
}

fn download(id: i64, name: &str, state: dl_engine::State, done: u64, size: u64) -> View {
    let chunks = (0..24).map(|i| {
        let (len, from) = (size / 24, size / 24 * i);
        ChunkView { done: done.saturating_sub(from).min(len), size: Some(len), adapter: Some(if i % 3 == 0 { "wifi" } else { "eth" }.into()), busy: (i == 12) as u8 * 2 }
    }).collect();
    let running = state == dl_engine::State::Running;
    let speeds = if running { BTreeMap::from([("eth".into(), 180_000_000), ("wifi".into(), 60_000_000)]) } else { BTreeMap::new() };
    View {
        id, name: name.into(), url: format!("https://example.com/{name}"), path: Some(format!(r"C:\Downloads\{name}").into()), size: Some(size), done, bps: speeds.values().sum(), speeds, stage: None, options: Options::default(),
        server: Some(Server { ranges: true, etag: Some("\"5f3a\"".into()), modified: None }), state, error: (state == dl_engine::State::Failed).then(|| "The server closed the connection. Try again later.".into()), chunks,
    }
}

fn rule(exe: &str, adapter: &str, group: Option<&str>) -> Rule {
    Rule { exe: exe.into(), adapter: adapter.into(), group: group.map(Into::into), strict: adapter == PRIORITY, ..Default::default() }
}

fn window(page: Page) -> Harness<'static, Gui> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!("netforge-gui-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (tx, rx) = channel();
    let post = Post { tx, ctx: egui::Context::default(), rt: rt.handle().clone() };
    let engine = rt.block_on(Engine::open(Arc::new(Fake), &dir.join("test.db"), &dir, Config { tools: folder("tools"), ..Default::default() })).unwrap();
    let app = Arc::new(App { engine, live: Mutex::default(), bridge: Default::default(), routing: Default::default(), archives: archives::Archives::new(&folder("tools")), post });
    let mut g = Gui::new(app, rx, rt, dir.join("sidebar"));
    g.page = page;
    for i in 0..60u64 {
        let view = |(k, a): (usize, Adapter)| AdapterView {
            rx_bps: (40 + (i * 7 + k as u64 * 13) % 50) * 3_000_000, tx_bps: 2_000_000 + i * 50_000, best: k == 0, paced: false, high_tx: 400_000, bulk_tx: 90_000, used: 31_000_000_000,
            health: Health { rtt_ms: Some(12.0 + k as f64 * 9.0), jitter_ms: Some(1.4), loss: k as f64 * 2.0 },
            prefs: AdapterPrefs { color: networks::COLORS[k].into(), nickname: if k == 1 { "Phone".into() } else { String::new() }, budget: (k == 1).then_some(Budget { period: Period::Month, bytes: 40_000_000_000, stop: true }), ..Default::default() }, adapter: a,
        };
        g.show_adapters(Fake.list().unwrap().into_iter().enumerate().map(view).collect());
    }
    use dl_engine::State::*;
    g.show_downloads(vec![download(1, "notes.pdf", Done, 2_400_000, 2_400_000), download(2, "photos.zip", Done, 88_000_000, 88_000_000), download(3, "broken.iso", Failed, 9_000_000, 700_000_000), download(4, "music.7z", Paused, 90_000_000, 210_000_000), download(5, "ubuntu-24.04-desktop-amd64.iso", Running, 2_900_000_000, 6_100_000_000)]);
    let setup = Setup { default: Some("eth".into()), priority: Some("wifi".into()), groups: vec![Group { name: "Games".into(), adapter: PRIORITY.into(), tier: None }], rules: vec![rule(r"C:\Games\Game\game.exe", PRIORITY, Some("Games")), rule(r"C:\Apps\browser.exe", DEFAULT, None)] };
    let rules = setup.rules.iter().map(|r| RuleView {
        status: Status { rule: r.clone(), state: RuleState::Active, why: None, target: Some(if r.strict { "wifi" } else { "eth" }.into()), effective: Some(if r.strict { Tier::Game } else { Tier::Normal }), programs: vec![r.exe.clone()] }, running: r.strict, anti_cheat: None,
    }).collect();
    g.routing = Some(Arc::new(Routing { service: "on", active: true, config: net_router::rules::Config { qos: true, setup, ..Default::default() }, rules, reserved: Default::default(), busy: Default::default(), problem: None }));
    g.programs = Arc::new([r"C:\Games\Game\game.exe", r"C:\Apps\chat.exe", r"C:\Apps\editor.exe"].iter().enumerate().map(|(i, p)| Seen { path: p.to_string(), window: true, pid: 100 + i as u32, sockets: 3, rx: 1_500_000 * i as u64, tx: 90_000 }).collect());
    let mut w = Harness::builder().with_size([1240.0, 760.0]).with_max_steps(60).wgpu().with_context_setup(kit::setup).build_ui_state(|ui, g: &mut Gui| g.draw(ui), g);
    w.run_ok();
    w
}

/// With NETFORGE_SHOTS set to a folder, the pictures go there for a look.
/// Then run with `-- --test-threads=1`, as graphics drivers can crash when several tests draw at once.
fn shot(w: &mut Harness<Gui>, name: &str) {
    if let Some(dir) = std::env::var_os("NETFORGE_SHOTS") {
        w.render().unwrap().save(Path::new(&dir).join(format!("{name}.png"))).unwrap();
    }
}

/// Right-clicks at the left of a row and returns what the menu offers.
fn menu(w: &mut Harness<Gui>, row: &str, offers: &[&str]) {
    let rect = w.get_all_by_label(row).next().unwrap().rect();
    at(w, rect.left_center() + egui::vec2(8.0, 0.0));
    for o in offers {
        assert!(w.query_all_by_label(o).next().is_some(), "{row}: the menu lacks {o}");
    }
}

fn at(w: &mut Harness<Gui>, pos: egui::Pos2) {
    w.hover_at(pos);
    for pressed in [true, false] {
        w.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: Default::default() });
    }
    w.run_ok();
}

#[test]
fn downloads_have_menus() {
    let mut w = window(Page::Downloads);
    shot(&mut w, "downloads");
    menu(&mut w, "ubuntu-24.04-desktop-amd64.iso", &["Pause", "Details", "Copy link", "Delete"]);
    shot(&mut w, "downloads-menu");
    w.get_by_label("Details").click();
    w.run_ok();
    std::thread::sleep(Duration::from_millis(200));
    w.run_ok();
    assert!(w.state().open.is_some_and(|o| o.0 == 5), "the menu opens the details");
    shot(&mut w, "inspector");
    menu(&mut w, "photos.zip", &["Show in folder", "Extract", "Look inside", "Clear from the list"]);
    w.key_press(egui::Key::Escape);
    w.run_ok();
    assert!(w.query_by_label("Look inside").is_none(), "Esc closes the menu");
    at(&mut w, egui::pos2(500.0, 700.0));
    assert!(w.query_by_label("Paste & download").is_some(), "empty space has a menu");
}

#[test]
fn networks_have_menus() {
    let mut w = window(Page::Networks);
    shot(&mut w, "networks");
    at(&mut w, egui::pos2(230.0, 85.0));
    for o in ["Don't use for downloads", "Stop being the default connection", "Copy the IP address"] {
        assert!(w.query_by_label(o).is_some(), "the menu lacks {o}");
    }
    shot(&mut w, "networks-menu");
}

#[test]
fn programs_have_menus() {
    let mut w = window(Page::Routing);
    shot(&mut w, "routing");
    w.set_size(egui::vec2(1240.0, 1000.0));
    w.run_ok();
    menu(&mut w, "chat", &["Pin to the priority connection", "Use Ethernet", "Move to the group Games", "Copy path"]);
    shot(&mut w, "routing-menu");
}

#[test]
fn archives_have_menus() {
    let mut w = window(Page::Archiver);
    shot(&mut w, "archiver-empty");
    let dir = std::env::temp_dir().join(format!("netforge-gui-archive-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("files").join("inner")).unwrap();
    for name in ["a.txt", "b.txt", "inner/c.txt"] {
        std::fs::write(dir.join("files").join(name), name.repeat(500)).unwrap();
    }
    let job = archiver::Create { sources: vec![dir.join("files")], dir: dir.clone(), name: "test".into(), format: archiver::Format::Zip, level: 5, threads: 1, volume: 0 };
    w.state_mut().app.archives.start(archives::Work::Create(job), None, false, false);
    let until = Instant::now() + Duration::from_secs(20);
    while !dir.join("test.zip").exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    w.state_mut().load(dir.join("test.zip"), None);
    while w.query_all_by_label("files").next().is_none() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
        w.state_mut().catch_up();
        w.run_ok();
    }
    w.get_all_by_label("files").last().unwrap();
    shot(&mut w, "archiver");
    let row = w.get_all_by_label("files").map(|n| n.rect()).max_by(|a, b| a.left().total_cmp(&b.left())).unwrap();
    at(&mut w, row.left_center() + egui::vec2(200.0, 0.0));
    for o in ["Open", "Extract", "Extract to…", "Copy name"] {
        assert!(w.query_by_label(o).is_some(), "the menu lacks {o}");
    }
    shot(&mut w, "archiver-menu");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn text_fields_have_menus() {
    let mut w = window(Page::Settings);
    shot(&mut w, "settings");
    menu(&mut w, "Link to download", &["Paste", "Select all"]);
    shot(&mut w, "field-menu");
    w.state_mut().page = Page::Bridge;
    w.key_press(egui::Key::Escape);
    w.run_ok();
    shot(&mut w, "bridge");
    w.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::K);
    w.run_ok();
    assert!(w.query_by_label("Paste & Download").is_some(), "Ctrl+K opens the palette");
    shot(&mut w, "palette");
    w.key_press(egui::Key::Escape);
    w.run_ok();
    assert!(w.query_by_label("Paste & Download").is_none(), "Esc closes the palette");
}

/// An idle window must not draw again and again.
#[test]
fn rests_when_nothing_changes() {
    for page in [Page::Downloads, Page::Networks, Page::Routing, Page::Archiver, Page::Settings] {
        let mut w = window(page);
        w.run_ok();
        let wait = w.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        assert!(wait > Duration::from_millis(400), "draws again after {wait:?}");
    }
}

#[test]
fn offers_the_update() {
    let mut w = window(Page::Downloads);
    assert!(w.query_by_label("Update now").is_none());
    w.state_mut().update = Some(update::Ready { version: "9.9.9".into(), setup: "none.exe".into() });
    w.run_ok();
    w.get_by_label("Update now");
    shot(&mut w, "update");
    w.state_mut().page = Page::Settings;
    w.run_ok();
    w.get_all_by_label("Automatic updates").last().unwrap().click();
    w.run_ok();
    assert!(!w.state().prefs.auto_update);
    shot(&mut w, "settings");
}
