#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod archives;
mod archiver_page;
mod bridge;
mod charts;
mod downloads;
mod format;
mod gui;
mod kit;
mod networks;
mod pages;
mod routing;
mod routing_page;
#[cfg(test)]
mod tests;
mod update;

use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dl_engine::{AdapterPrefs, Config, Engine, Pace, Period};
use eframe::egui;
use multi_nic::{Adapter, AdapterSource, Health, Kind, Meter, Pings, Rate, System, best};

use gui::Gui;

const PING: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);

#[derive(Clone)]
pub struct AdapterView {
    pub adapter: Adapter,
    pub rx_bps: u64,
    pub tx_bps: u64,
    pub health: Health,
    /// The best choice for games and calls.
    pub best: bool,
    /// Downloads on it make room for a game or call.
    pub paced: bool,
    /// Sent by programs in the upper tiers, and in the background.
    pub high_tx: u64,
    pub bulk_tx: u64,
    pub prefs: AdapterPrefs,
    /// Bytes NetForge loaded through it, in the budget's period or this month.
    pub used: u64,
}

#[derive(Default)]
struct Live {
    rates: HashMap<String, Rate>,
    pings: HashMap<String, Pings>,
    paces: HashMap<String, (Pace, u64)>,
}

type Job = Box<dyn FnOnce(&mut Gui) + Send>;

/// Brings news from the engines to the window.
#[derive(Clone)]
pub struct Post {
    tx: Sender<Job>,
    ctx: egui::Context,
    pub rt: tokio::runtime::Handle,
}

impl Post {
    pub fn tell(&self, job: impl FnOnce(&mut Gui) + Send + 'static) {
        let _ = self.tx.send(Box::new(job));
        self.ctx.request_repaint();
    }
}

pub struct App {
    pub engine: Engine,
    live: Mutex<Live>,
    pub bridge: bridge::State,
    pub routing: routing::Shared,
    pub archives: archives::Archives,
    pub post: Post,
}

pub type Answer<T> = Result<T, String>;

pub fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl App {
    fn views(&self, adapters: Vec<Adapter>) -> Vec<AdapterView> {
        let live = self.live.lock().unwrap();
        let best = best(adapters.iter().filter(|a| a.is_online() && a.kind != Kind::Virtual).filter_map(|a| Some((a.id.as_str(), live.pings.get(&a.id)?)))).map(str::to_owned);
        let sent = self.routing.sent.lock().unwrap();
        let view = |a: Adapter| {
            let rate = live.rates.get(&a.id).copied().unwrap_or_default();
            let prefs = self.engine.adapter_prefs(&a.id);
            let used = self.engine.used(&a.id, prefs.budget.as_ref().map_or(Period::Month, |b| b.period));
            AdapterView { rx_bps: rate.rx_bps, tx_bps: rate.tx_bps, health: live.pings.get(&a.id).map(Pings::health).unwrap_or_default(), best: best.as_ref() == Some(&a.id),
                paced: live.paces.get(&a.id).is_some_and(|p| p.1 > 0), high_tx: sent.get(&a.id).map_or(0, |s| s.0), bulk_tx: sent.get(&a.id).map_or(0, |s| s.1), prefs, used, adapter: a }
        };
        adapters.into_iter().map(view).collect()
    }
}

/// Gives new adapters a colour of their own, which then stays with them.
async fn color_new(engine: &Engine, list: &[Adapter]) {
    for a in list.iter().filter(|a| a.is_online() || a.kind != Kind::Virtual) {
        let prefs = engine.adapter_prefs(&a.id);
        if prefs.color.is_empty() {
            let taken: Vec<String> = list.iter().map(|a| engine.adapter_prefs(&a.id).color).collect();
            let wifi = (a.kind == Kind::Wifi).then_some("#fb7185");
            let color = wifi.into_iter().chain(networks::COLORS).find(|c| !taken.iter().any(|t| t == c)).unwrap_or(networks::COLORS[0]);
            let _ = engine.set_adapter_prefs(&a.id, AdapterPrefs { color: color.into(), ..prefs }).await;
        }
    }
}

/// A folder beside the app, or in the project while developing.
pub fn folder(name: &str) -> PathBuf {
    let beside = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join(name)));
    beside.filter(|t| t.is_dir()).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap().join(name))
}

async fn telemetry(app: Arc<App>) {
    let mut meter = Meter::default();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tick.tick().await;
        let Ok(list) = System.list() else { continue };
        color_new(&app.engine, &list).await;
        app.live.lock().unwrap().rates = meter.update(&list, Instant::now());
        let mut waits = vec![];
        for a in list.iter().filter(|a| a.is_online()).cloned() {
            waits.push(tokio::task::spawn_blocking(move || (System.ping(&a, PING, Duration::from_millis(900)), a.id)));
        }
        let mut speeds: HashMap<String, f64> = HashMap::new();
        for v in app.engine.list().await {
            v.speeds.into_iter().for_each(|(id, bps)| *speeds.entry(id).or_default() += bps as f64 / 8.0);
        }
        let mut answers = HashMap::new();
        for w in waits {
            if let Ok((rtt, id)) = w.await {
                answers.insert(id, rtt);
            }
        }
        let busy = app.routing.busy.lock().unwrap().clone();
        // Two connections to one router share its way to the internet.
        let gateways: HashSet<_> = list.iter().filter(|a| busy.contains(&a.id)).map(|a| a.gateway).collect();
        {
            let mut live = app.live.lock().unwrap();
            live.pings.retain(|id, _| answers.contains_key(id));
            live.paces.retain(|id, _| answers.contains_key(id));
            for a in &list {
                let Some(rtt) = answers.get(&a.id) else { continue };
                live.pings.entry(a.id.clone()).or_default().add(*rtt);
                let pace = live.paces.entry(a.id.clone()).or_default();
                pace.1 = pace.0.update(rtt.map(|t| t.as_secs_f64() * 1000.0), speeds.get(&a.id).copied().unwrap_or(0.0), gateways.contains(&a.gateway));
                app.engine.pace(&a.id, pace.1);
            }
        }
        let views = app.views(list);
        app.post.tell(move |g| g.show_adapters(views));
    }
}

async fn downloads(app: Arc<App>) {
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let (mut last, mut tasks) = (String::new(), vec![]);
    let mut arrivals = archives::Arrivals::default();
    loop {
        tick.tick().await;
        let list = app.engine.list().await;
        archives::arrived(&app, &mut arrivals, &list);
        let now = serde_json::to_string(&list).unwrap_or_default();
        if now != last {
            last = now;
            app.post.tell(move |g| g.show_downloads(list));
        }
        let views = app.archives.views();
        if views != tasks {
            tasks = views.clone();
            app.post.tell(move |g| g.tasks = Arc::new(views));
        }
    }
}

/// Two copies would write to the same files. A second one brings the first to the front and ends.
fn only_one(name: &str) -> Option<isize> {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    let name: Vec<u16> = format!("Local\\{name}.show\0").encode_utf16().collect();
    // SAFETY: the name ends with a zero, and the handle stays open until the program ends.
    unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(event);
            return None;
        }
        Some(event as isize)
    }
}

/// Waits for second copies.
fn wait_for_others(event: isize, ctx: egui::Context) {
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    std::thread::spawn(move || {
        // SAFETY: nobody closes the event.
        while unsafe { WaitForSingleObject(event as _, INFINITE) } == 0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }
    });
}

/// eframe closes only while it draws, which a minimized window never does, so closing it from the taskbar did nothing.
fn close_while_minimized(window: &impl raw_window_handle::HasWindowHandle) {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, SW_RESTORE, ShowWindow, WM_CLOSE};
    unsafe extern "system" fn watch(window: HWND, message: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
        // SAFETY: Windows calls this with its own values, on the window's thread.
        unsafe {
            if message == WM_CLOSE && IsIconic(window) != 0 {
                ShowWindow(window, SW_RESTORE);
            }
            DefSubclassProc(window, message, w, l)
        }
    }
    if let Ok(raw_window_handle::RawWindowHandle::Win32(h)) = window.window_handle().map(|h| h.as_raw()) {
        // SAFETY: this runs on the window's thread, and `watch` stays valid as long as the program runs.
        unsafe { SetWindowSubclass(h.hwnd.get() as _, Some(watch), 1, 0) };
    }
}

/// Where Windows keeps this user's downloads, also when they moved the folder.
fn download_dir() -> Option<PathBuf> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath};
    let mut at = std::ptr::null_mut();
    // SAFETY: on success Windows gives a text that ends with a zero, and that is freed here.
    unsafe {
        let ok = SHGetKnownFolderPath(&FOLDERID_Downloads, 0, std::ptr::null_mut(), &mut at) >= 0;
        let path = ok.then(|| {
            let len = (0..).take_while(|i| *at.add(*i) != 0).count();
            PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(at, len)))
        });
        CoTaskMemFree(at as _);
        path
    }
}

fn start(ctx: &egui::Context, data: PathBuf, rt: tokio::runtime::Runtime) -> Result<Gui, Box<dyn std::error::Error + Send + Sync>> {
    std::fs::create_dir_all(&data)?;
    let dir = download_dir().ok_or("Windows didn't say where downloads go")?;
    let (tx, rx) = channel();
    let post = Post { tx, ctx: ctx.clone(), rt: rt.handle().clone() };
    let engine = rt.block_on(Engine::open(Arc::new(System), &data.join("downloads.db"), &dir, Config { tools: folder("tools"), ..Default::default() }))?;
    let app = Arc::new(App { engine, live: Mutex::default(), bridge: Default::default(), routing: Default::default(), archives: archives::Archives::new(&folder("tools")), post });
    // A copy for testing leaves the browsers to the installed app.
    if !testing() {
        bridge::start(&app);
    }
    routing::start(app.clone());
    if !testing() {
        update::start(app.clone(), &data);
    }
    rt.spawn(telemetry(app.clone()));
    rt.spawn(downloads(app.clone()));
    Ok(Gui::new(app, rx, rt, data.join("sidebar")))
}

/// A copy for testing gets its own files, so that it can run beside the installed app.
fn testing() -> bool {
    cfg!(debug_assertions) || std::env::var_os("NETFORGE_TEST").is_some()
}

fn main() -> eframe::Result {
    let name = if testing() { "app.netforge.desktop.dev" } else { "app.netforge.desktop" };
    let Some(event) = only_one(name) else { return Ok(()) };
    let data = ipc::data_dir().expect("Windows didn't say where app data goes").with_file_name(name);
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("NetForge couldn't start");
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default();
    let viewport = egui::ViewportBuilder::default().with_title("NetForge").with_inner_size([1240.0, 760.0]).with_min_inner_size([860.0, 480.0]).with_decorations(false).with_has_shadow(true).with_icon(icon);
    let options = eframe::NativeOptions { viewport, centered: true, persist_window: false, ..Default::default() };
    let done = eframe::run_native("NetForge", options, Box::new(move |cc| {
        kit::setup(&cc.egui_ctx);
        close_while_minimized(cc);
        wait_for_others(event, cc.egui_ctx.clone());
        Ok(Box::new(start(&cc.egui_ctx, data, rt)?))
    }));
    if let Err(e) = &done {
        rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("NetForge couldn't start").set_description(e.to_string()).show();
    }
    done
}
