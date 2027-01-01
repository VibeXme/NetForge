//! The window: its frame, what it knows, and how it asks the engines for work.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use archiver::{Extract, Place};
use dl_engine::{AdapterPrefs, AppPrefs, Found, Item, Options, Quality, Request, State, Track, View as Download};
use eframe::egui::{self, Align, Align2, Area, Color32, Context, CursorIcon, Frame, Id, Key, Modal, Modifiers, Order, Pos2, Rect, ResizeDirection, ScrollArea, Sense, Stroke, TextureHandle, Ui, ViewportCommand, WidgetInfo, Role, pos2, vec2};
use multi_nic::Kind;
use net_router::rules::{Config, DEFAULT, Rule};

use crate::archives::{TaskView, Work};
use crate::archiver_page::Desk;
use crate::charts::Sample;
use crate::format::{color, label, last, program_name, quality, score, size, speed};
use crate::kit::*;
use crate::routing::{Routing, Seen};
use crate::routing_page::RoutingView;
use crate::{AdapterView, Answer, App, Job, bridge, routing, text};

#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    Downloads,
    Networks,
    Routing,
    Archiver,
    Bridge,
    Settings,
}

const PAGES: [(Page, &str, Icon); 6] = [
    (Page::Downloads, "Downloads", Icon::ArrowDownToLine),
    (Page::Networks, "Networks", Icon::Network),
    (Page::Routing, "App Routing", Icon::Split),
    (Page::Archiver, "Archiver", Icon::Archive),
    (Page::Bridge, "Extension Bridge", Icon::Puzzle),
    (Page::Settings, "Settings", Icon::Settings),
];

#[derive(Default)]
struct QuickAdd {
    url: String,
    busy: bool,
    error: String,
    page: Option<(String, String, Vec<Track>)>,
    folder: Option<(String, Vec<Item>)>,
    more: bool,
    checksum: String,
    cap: u64,
    focus: bool,
}

impl QuickAdd {
    fn close(&mut self) {
        (self.page, self.folder, self.more) = (None, None, false);
        self.error.clear();
    }
}

#[derive(Default)]
struct Palette {
    query: String,
    at: usize,
}

struct Action {
    name: String,
    hint: String,
    color: Option<Color32>,
    run: Box<dyn FnOnce(&mut Gui)>,
}

fn act(name: impl Into<String>, hint: impl Into<String>, run: impl FnOnce(&mut Gui) + 'static) -> Action {
    Action { name: name.into(), hint: hint.into(), color: None, run: Box::new(run) }
}

pub struct Gui {
    pub app: Arc<App>,
    news: Receiver<Job>,
    rt: Option<tokio::runtime::Runtime>,
    /// Belongs to this window, so that it can't get lost behind it.
    dialog: Option<rfd::FileDialog>,
    rail: PathBuf,
    narrow: bool,
    pub page: Page,
    pub adapters: Arc<Vec<AdapterView>>,
    pub downloads: Arc<Vec<Download>>,
    pub tasks: Arc<Vec<TaskView>>,
    pub prefs: AppPrefs,
    pub bridge: Option<bridge::Status>,
    pub routing: Option<Arc<Routing>>,
    pub programs: Arc<Vec<Seen>>,
    pub problem: String,
    /// A new version that is installed when NetForge closes.
    pub update: Option<crate::update::Ready>,
    /// Install it although updates are off, and open NetForge again.
    reopen: bool,
    pub received: HashMap<String, VecDeque<u64>>,
    pub sent: HashMap<String, VecDeque<u64>>,
    pub samples: HashMap<i64, VecDeque<Sample>>,
    sampled: Option<Instant>,
    /// The download whose details are open, and since when.
    pub open: Option<(i64, Instant)>,
    pub connections: bool,
    quick: QuickAdd,
    palette: Option<Palette>,
    /// The program that was in front before NetForge.
    front: Option<String>,
    /// Text that is being changed and isn't saved yet.
    drafts: HashMap<Id, String>,
    pub icons: HashMap<String, Option<TextureHandle>>,
    pub view: RoutingView,
    pub desk: Desk,
}

fn keep(values: &mut VecDeque<u64>, new: u64) {
    if values.len() == 60 {
        values.pop_front();
    }
    values.push_back(new);
}

impl Gui {
    pub fn new(app: Arc<App>, news: Receiver<Job>, rt: tokio::runtime::Runtime, rail: PathBuf) -> Self {
        Gui {
            prefs: app.engine.app_prefs(), update: None, reopen: false, bridge: bridge::status(&app).ok(), narrow: std::fs::read(&rail).is_ok_and(|t| t == b"narrow"), app, news, rt: Some(rt), dialog: None, rail,
            page: Page::Downloads, adapters: Arc::default(), downloads: Arc::default(), tasks: Arc::default(), routing: None, programs: Arc::default(), problem: String::new(),
            received: HashMap::new(), sent: HashMap::new(), samples: HashMap::new(), sampled: None, open: None, connections: true, quick: QuickAdd { focus: true, ..Default::default() }, palette: None, front: None,
            drafts: HashMap::new(), icons: HashMap::new(), view: RoutingView::default(), desk: Desk::default(),
        }
    }

    pub fn show_adapters(&mut self, mut list: Vec<AdapterView>) {
        // Virtual adapters without a way to the internet only add noise.
        list.retain(|a| a.adapter.is_online() || a.adapter.kind != Kind::Virtual);
        for (all, now) in [(&mut self.received, (|a| a.rx_bps) as fn(&AdapterView) -> u64), (&mut self.sent, |a| a.tx_bps)] {
            all.retain(|id, _| list.iter().any(|a| a.adapter.id == *id));
            list.iter().for_each(|a| keep(all.entry(a.adapter.id.clone()).or_default(), now(a)));
        }
        self.adapters = Arc::new(list);
    }

    pub fn show_downloads(&mut self, list: Vec<Download>) {
        // Two samples a second are plenty for a chart of one minute.
        if self.sampled.is_none_or(|t| t.elapsed() >= Duration::from_millis(450)) {
            self.sampled = Some(Instant::now());
            self.samples.retain(|id, _| list.iter().any(|d| d.id == *id));
            for d in list.iter().filter(|d| d.state == State::Running) {
                let all = self.samples.entry(d.id).or_default();
                if all.len() == 120 {
                    all.pop_front();
                }
                all.push_back(d.speeds.clone());
            }
        }
        self.downloads = Arc::new(list);
    }

    pub fn look_at_bridge(&mut self) {
        self.bridge = bridge::status(&self.app).ok();
    }

    pub fn settle(&mut self, result: Answer<()>) {
        self.problem = result.err().unwrap_or_default();
    }

    /// Works in the background, and comes back to the window with the answer.
    pub fn later<T: Send + 'static>(&self, work: impl Future<Output = Answer<T>> + Send + 'static, then: impl FnOnce(&mut Gui, Answer<T>) + Send + 'static) {
        let post = self.app.post.clone();
        self.app.post.rt.spawn(async move {
            let answer = work.await;
            post.tell(move |g| then(g, answer));
        });
    }

    /// The same, where a failure is shown above the page.
    pub fn attempt<T: Send + 'static>(&self, work: impl Future<Output = Answer<T>> + Send + 'static, then: impl FnOnce(&mut Gui, T) + Send + 'static) {
        self.later(work, |g, answer| match answer {
            Ok(v) => {
                g.problem.clear();
                then(g, v);
            }
            Err(e) => g.problem = e,
        });
    }

    /// Lets the user pick files, or one folder. Nothing happens when they cancel.
    pub fn choose(&self, folder: bool, title: &str, kinds: Option<(&str, &[&str])>, then: impl FnOnce(&mut Gui, Vec<PathBuf>) + Send + 'static) {
        let mut dialog = self.dialog.clone().unwrap_or_default().set_title(title);
        if let Some((name, kinds)) = kinds {
            dialog = dialog.add_filter(name, kinds);
        }
        let post = self.app.post.clone();
        std::thread::spawn(move || {
            let picked = if folder { dialog.pick_folder().map(|f| vec![f]) } else { dialog.pick_files() };
            if let Some(paths) = picked.filter(|p| !p.is_empty()) {
                post.tell(move |g| then(g, paths));
            }
        });
    }

    pub fn color(&self, id: Option<&str>) -> Color32 {
        color(self.adapters.iter().find(|a| Some(a.adapter.id.as_str()) == id).map_or("", |a| &a.prefs.color))
    }

    pub fn save_adapter(&mut self, id: &str, change: impl FnOnce(&mut AdapterPrefs)) {
        let Some(a) = Arc::make_mut(&mut self.adapters).iter_mut().find(|a| a.adapter.id == id) else { return };
        change(&mut a.prefs);
        let (app, id, prefs) = (self.app.clone(), id.to_owned(), a.prefs.clone());
        self.attempt(async move { app.engine.set_adapter_prefs(&id, prefs).await.map_err(text) }, |_, _| {});
    }

    pub fn save_app(&mut self, change: impl FnOnce(&mut AppPrefs)) {
        change(&mut self.prefs);
        let (app, prefs) = (self.app.clone(), self.prefs.clone());
        self.attempt(async move { app.engine.set_app_prefs(prefs).await.map_err(text) }, |_, _| {});
    }

    pub fn save_routing(&mut self, change: impl FnOnce(&mut Config)) {
        let Some(now) = &mut self.routing else { return };
        let config = &mut Arc::make_mut(now).config;
        change(config);
        let config = config.clone();
        self.later(routing::set(config), |g, answer| match answer {
            Ok(r) => {
                g.problem.clear();
                g.routing = Some(Arc::new(r));
            }
            // After a refusal the page shows what really holds.
            Err(e) => {
                g.problem = e;
                g.later(routing::now(), |g, r| g.routing = r.ok().map(Arc::new).or(g.routing.take()));
            }
        });
    }

    /// Changes a program's rule, or makes one.
    pub fn save_rule(&mut self, exe: &str, change: impl FnOnce(&mut Rule)) {
        self.save_routing(|c| {
            let at = c.setup.rules.iter().position(|r| r.exe.eq_ignore_ascii_case(exe)).unwrap_or_else(|| {
                c.setup.rules.push(Rule { exe: exe.into(), adapter: DEFAULT.into(), ..Default::default() });
                c.setup.rules.len() - 1
            });
            change(&mut c.setup.rules[at]);
        });
    }

    pub fn drop_rule(&mut self, exe: &str) {
        self.save_routing(|c| c.setup.rules.retain(|r| !r.exe.eq_ignore_ascii_case(exe)));
    }

    /// Unpacks beside the archive, into a folder of its own where it needs one.
    pub fn unpack(&mut self, archive: PathBuf) {
        let Some(to) = archive.parent().map(Into::into) else { return };
        self.app.archives.start(Work::Extract(Extract { archive, to, place: Place::Smart, pick: vec![], base: String::new(), save_space: self.prefs.save_space, batch: archiver::BATCH }), None, false, false);
    }

    /// A field that keeps its text while it is being changed. Gives what is typed, and true once it is complete.
    pub fn edit(&mut self, ui: &mut Ui, id: Id, now: &str, field: Field, at: egui::Vec2) -> Option<(String, bool)> {
        let mut text = self.drafts.get(&id).cloned().unwrap_or_else(|| now.into());
        let r = field.show(ui, id, &mut text, at);
        if r.changed() {
            self.drafts.insert(id, text.clone());
        }
        if r.lost_focus() {
            return self.drafts.remove(&id).map(|t| (t, true));
        }
        r.changed().then_some((text, false))
    }

    /// Returns the password once the user confirms it. It stays in memory only.
    pub fn password(&mut self, ui: &mut Ui, id: Id, label: &str, width: f32, height: f32) -> Option<String> {
        let mut text = self.drafts.remove(&id).unwrap_or_default();
        let r = Field { hint: "Password", label, secret: true, ..Default::default() }.show(ui, id, &mut text, vec2(width, height));
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let done = button("Unlock").height(height).enabled(!text.is_empty()).show(ui) || enter;
        if done && !text.is_empty() {
            return Some(text);
        }
        if !text.is_empty() {
            self.drafts.insert(id, text);
        }
        None
    }

    pub fn each(&mut self, state: State) {
        for d in self.downloads.clone().iter().filter(|d| d.state == state) {
            if state == State::Running { self.pause(d.id) } else { self.resume(d.id) }
        }
    }

    pub fn pause(&self, id: i64) {
        let app = self.app.clone();
        self.attempt(async move { app.engine.pause(id).await.map_err(text) }, |_, _| {});
    }

    pub fn resume(&self, id: i64) {
        let app = self.app.clone();
        self.attempt(async move { app.engine.resume(id).await.map_err(text) }, |_, _| {});
    }

    pub fn paste_and_download(&mut self) {
        match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
            Ok(link) => self.go(link),
            Err(_) => self.problem = "The clipboard holds no text. Copy a link first.".into(),
        }
    }

    pub fn start(&mut self, url: String, track: Option<(Quality, String)>) {
        let q = &self.quick;
        let checksum = Some(q.checksum.trim().to_owned()).filter(|c| !c.is_empty());
        let (quality, title) = track.unzip();
        let (app, options) = (self.app.clone(), Options { checksum, cap: q.cap, quality, title, ..Default::default() });
        self.quick.busy = true;
        self.later(async move { app.engine.add(Request { url, options, headers: vec![] }).await.map_err(text) }, |g, answer| match answer {
            Ok(_) => (g.quick, g.page) = (QuickAdd::default(), Page::Downloads),
            Err(e) => (g.quick.busy, g.quick.error) = (false, e),
        });
    }

    /// Downloads a file at once, and asks for the quality of a video.
    fn go(&mut self, link: String) {
        let link = link.trim().to_owned();
        if link.is_empty() || self.quick.busy {
            return;
        }
        (self.quick.url, self.quick.page, self.quick.folder, self.quick.busy) = (link.clone(), None, None, true);
        self.quick.error.clear();
        let (app, url) = (self.app.clone(), link.clone());
        self.later(async move { app.engine.inspect(&url, vec![]).await.map_err(text) }, |g, answer| {
            g.quick.busy = false;
            match answer {
                Ok(Found::Page(p)) => (g.quick.more, g.quick.page) = (false, Some((link, p.title, p.tracks))),
                Ok(Found::Folder { name, files }) => (g.quick.more, g.quick.folder) = (false, Some((name, files))),
                Ok(Found::File { .. }) => g.start(link, None),
                Err(e) => g.quick.error = e,
            }
        });
    }

    fn quick_add(&mut self, ui: &mut Ui, rect: Rect) {
        let id = Id::unique("quick");
        let focused = ui.memory(|m| m.has_focus(id));
        ui.painter().rect(rect, 6.0, ELEVATED, Stroke::new(1.0, if focused { STRONG } else { SUBTLE }), egui::StrokeKind::Inside);
        let text = Rect::from_min_max(rect.min + vec2(12.0, 0.0), rect.max - vec2(if self.quick.busy { 126.0 } else { 102.0 }, 0.0));
        let r = Field { hint: "Paste a link to a file, folder, video or torrent", label: "Link to download", ..Default::default() }.inside(ui, id, &mut self.quick.url, text);
        if std::mem::take(&mut self.quick.focus) {
            r.request_focus();
        }
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            self.go(self.quick.url.clone());
        }
        area(ui, Rect::from_min_max(pos2(text.right() + 4.0, rect.top()), rect.max - vec2(6.0, 0.0)), "quick tools", from_right(), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let keys = Rect::from_min_max(pos2(ui.max_rect().right() - 60.0, rect.top()), ui.max_rect().max);
            let open = ui.interact(keys, Id::unique("quick keys"), Sense::click());
            open.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Open the command palette"));
            kbd(ui, "K");
            kbd(ui, "Ctrl");
            if hand(open).clicked() {
                self.open_palette();
            }
            if icon_button(ui, Icon::SlidersHorizontal, "Checksum and speed cap", self.quick.more) {
                (self.quick.page, self.quick.folder, self.quick.more) = (None, None, !self.quick.more);
            }
            if self.quick.busy {
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                paint_icon(ui, Icon::LoaderCircle, r.center(), 15.0, DIM);
            }
        });
        if self.quick.error.is_empty() && self.quick.page.is_none() && self.quick.folder.is_none() && !self.quick.more {
            return;
        }
        let popup = Area::new(Id::unique("quick popup")).order(Order::Foreground).fixed_pos(pos2(rect.left(), rect.bottom() + 8.0)).show(ui.ctx(), |ui| {
            menu_frame().inner_margin(12).show(ui, |ui| {
                ui.set_width(rect.width() - 26.0);
                self.quick_details(ui);
            });
        }).response.rect;
        let away = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !popup.contains(p) && !rect.contains(p)));
        if away || ui.input(|i| i.key_pressed(Key::Escape)) {
            self.quick.close();
        }
    }

    fn quick_details(&mut self, ui: &mut Ui) {
        if !self.quick.error.is_empty() {
            t(&self.quick.error).color(BAD).select(ui);
        }
        if let Some((url, title, tracks)) = self.quick.page.clone() {
            head(&title).show(ui);
            ui.add_space(8.0);
            ScrollArea::vertical().max_height(288.0).show(ui, |ui| {
                for track in tracks {
                    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
                    let name = quality(track.quality);
                    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, &name));
                    ui.painter().rect_filled(rect, 6.0, fade(ui, r.id, r.hovered(), ELEVATED, HOVER));
                    let inner = rect.shrink2(vec2(8.0, 0.0));
                    t(&name).paint(ui, inner, Align::Min);
                    num(track.size.map_or("size unknown".into(), |s| format!("about {}", size(s)))).dim().paint(ui, inner, Align::Max);
                    if r.clicked() {
                        self.start(url.clone(), Some((track.quality, title.clone())));
                    }
                }
            });
        } else if let Some((name, files)) = &self.quick.folder {
            head(name).show(ui);
            ui.add_space(4.0);
            t(format!("A folder with {} files", files.len())).dim().show(ui);
            ui.add_space(12.0);
            if button("Download all").enabled(!self.quick.busy).show(ui) {
                let (app, files) = (self.app.clone(), files.clone());
                self.quick.busy = true;
                self.later(async move { app.engine.add_folder(files, vec![]).await.map_err(text) }, |g, answer| match answer {
                    Ok(_) => (g.quick, g.page) = (QuickAdd::default(), Page::Downloads),
                    Err(e) => (g.quick.busy, g.quick.error) = (false, e),
                });
            }
        } else if self.quick.more {
            t("SHA-256 or MD5 checksum, to verify the file").size(12.0).dim().show(ui);
            ui.add_space(4.0);
            let width = ui.available_width();
            Field { label: "Checksum", mono: true, ..Default::default() }.show(ui, Id::unique("checksum"), &mut self.quick.checksum, vec2(width, 32.0));
            ui.add_space(12.0);
            t("Speed cap for this download").size(12.0).dim().show(ui);
            if let Some(cap) = cap_slider(ui, self.quick.cap, "Speed cap for this download") {
                self.quick.cap = cap;
            }
            ui.add_space(12.0);
            if button("Download").enabled(!self.quick.busy && !self.quick.url.trim().is_empty()).show(ui) {
                self.go(self.quick.url.clone());
            }
        }
    }

    fn title_bar(&mut self, ui: &mut Ui, rect: Rect) {
        ui.painter().rect_filled(rect, 0.0, SURFACE);
        hline(ui, rect.x_range(), rect.bottom() - 1.0);
        let bar = ui.interact(rect, Id::unique("title"), Sense::click_and_drag());
        if bar.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
        let large = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        if bar.double_clicked() {
            ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!large));
        }
        let name = head("NetForge").paint(ui, Rect::from_min_max(rect.min + vec2(16.0, 0.0), rect.max), Align::Min);
        let right = rect.right() - 132.0;
        for (i, (icon, label, big)) in [(Icon::Minus, "Minimize", 14.0), (Icon::Square, "Maximize", 12.0), (Icon::X, "Close", 15.0)].into_iter().enumerate() {
            let at = Rect::from_min_size(pos2(right + 44.0 * i as f32, rect.top()), vec2(44.0, rect.height() - 1.0));
            let r = ui.interact(at, Id::unique(label), Sense::click());
            r.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
            ui.painter().rect_filled(at, 0.0, fade(ui, r.id, r.hovered(), SURFACE, HOVER));
            paint_icon(ui, icon, at.center(), big, fade(ui, r.id.with(1), r.hovered(), DIM, MAIN));
            if r.clicked() {
                ui.ctx().send_viewport_cmd([ViewportCommand::Minimized(true), ViewportCommand::Maximized(!large), ViewportCommand::Close][i].clone());
            }
        }
        let total: u64 = self.adapters.iter().map(|a| a.rx_bps).sum();
        let shares = Rect::from_center_size(pos2(right - 16.0 - 64.0, rect.center().y), vec2(128.0, 6.0));
        ui.painter().rect_filled(shares, 0.0, ELEVATED);
        let mut words = vec![];
        if total > 100_000 {
            let mut x = shares.left();
            for a in self.adapters.iter().filter(|a| a.rx_bps > 0) {
                let part = a.rx_bps as f32 / total as f32;
                let w = part * shares.width();
                ui.painter().rect_filled(Rect::from_min_size(pos2(x, shares.top()), vec2((w - 1.0).max(0.0), 6.0)), 0.0, color(&a.prefs.color));
                words.push(format!("{} {:.0}%", label(a), part * 100.0));
                x += w;
            }
        }
        let number = Rect::from_min_max(pos2(shares.left() - 112.0, rect.top()), pos2(shares.left() - 12.0, rect.bottom()));
        num(speed(total)).size(14.0).paint(ui, number, Align::Max);
        let about = if words.is_empty() { "Everything this PC receives now, and each connection's share".into() } else { words.join(", ") };
        ui.interact(number.union(shares), Id::unique("total"), Sense::hover()).on_hover_text(about);
        let left = name.right() + 16.0;
        self.quick_add(ui, Rect::from_min_size(pos2(left, rect.center().y - 16.0), vec2((number.left() - 16.0 - left).min(560.0), 32.0)));
    }

    fn rail(&mut self, ui: &mut Ui, rect: Rect) {
        ui.painter().rect_filled(rect, 0.0, SURFACE);
        ui.painter().vline(rect.right() - 0.5, rect.y_range(), Stroke::new(1.0, SUBTLE));
        let wide = rect.width() > 120.0;
        let inner = rect.shrink(8.0);
        let line = |ui: &mut Ui, y: f32, icon: Icon, name: &str, on: bool| {
            let at = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width() - 1.0, 32.0));
            let r = ui.interact(at, Id::unique(("rail", name)), Sense::click());
            r.widget_info(|| WidgetInfo::selected(Role::ListItem, true, on, name));
            let hot = on || r.hovered();
            ui.painter().rect_filled(at, 6.0, fade(ui, r.id, hot, SURFACE, HOVER));
            let tone = fade(ui, r.id.with(1), hot, DIM, MAIN);
            paint_icon(ui, icon, pos2(at.left() + 20.0, at.center().y), 16.0, tone);
            if wide {
                let words = t(name).color(tone);
                if on { words.medium() } else { words }.paint(ui, Rect::from_min_max(pos2(at.left() + 40.0, at.top()), at.max), Align::Min);
            }
            if wide { r.clicked() } else { r.on_hover_text(name).clicked() }
        };
        for (i, (page, name, icon)) in PAGES.into_iter().enumerate() {
            if line(ui, inner.top() + 34.0 * i as f32, icon, name, self.page == page) {
                self.page = page;
            }
        }
        let fold = if self.narrow { (Icon::PanelLeftOpen, "Widen the sidebar") } else { (Icon::PanelLeftClose, "Collapse") };
        if line(ui, inner.bottom() - 32.0, fold.0, fold.1, false) {
            self.narrow = !self.narrow;
            let _ = std::fs::write(&self.rail, if self.narrow { "narrow" } else { "wide" });
        }
        let slow = Rect::from_min_size(pos2(inner.left(), inner.bottom() - 68.0), vec2(inner.width() - 1.0, 32.0));
        let tone = if self.prefs.slow { WARN } else { MAIN };
        if wide {
            paint_icon(ui, Icon::Gauge, pos2(slow.left() + 20.0, slow.center().y), 16.0, tone);
            t("Slow Mode").color(tone).paint(ui, Rect::from_min_max(pos2(slow.left() + 40.0, slow.top()), slow.max), Align::Min);
        }
        if area(ui, Rect::from_min_max(slow.min, slow.max - vec2(if wide { 12.0 } else { 6.0 }, 0.0)), "slow", from_right(), |ui| switch(ui, self.prefs.slow, "Slow Mode")) {
            self.save_app(|p| p.slow = !p.slow);
        }
        for (i, (name, (state, on))) in [("Browser bridge", self.bridge_state()), ("App Routing", self.routing_state())].into_iter().enumerate() {
            let at = Rect::from_min_size(pos2(inner.left(), slow.top() - 28.0 * (i + 1) as f32), vec2(inner.width() - 1.0, 24.0));
            dot(ui, pos2(at.left() + 20.0, at.center().y), if on { OK } else { IDLE });
            if wide {
                t(name).size(12.0).dim().paint(ui, Rect::from_min_max(pos2(at.left() + 36.0, at.top()), at.max), Align::Min);
                t(state).size(12.0).dim().paint(ui, Rect::from_min_max(at.min, at.max - vec2(16.0, 0.0)), Align::Max);
            }
            ui.interact(at, Id::unique(("health", name)), Sense::hover()).on_hover_text(format!("{name}: {state}"));
        }
        hline(ui, inner.x_range(), slow.top() - 65.0);
    }

    /// Short enough for the sidebar.
    fn routing_state(&self) -> (&'static str, bool) {
        match self.routing.as_ref().map(|r| (r.service, r.active)) {
            Some(("on", true)) => ("On", true),
            Some(("old", _)) => ("Update", false),
            Some(("stopped", _)) => ("Stopped", false),
            _ => ("Off", false),
        }
    }

    fn bridge_state(&self) -> (&'static str, bool) {
        match &self.bridge {
            Some(b) if b.problem.is_none() && !b.installed.is_empty() => if b.seen.is_some() { ("On", true) } else { ("Ready", false) },
            _ => ("Off", false),
        }
    }

    pub fn serves(&self) -> bool {
        self.routing.as_ref().is_some_and(|r| r.service == "on")
    }

    fn open_palette(&mut self) {
        (self.palette, self.front) = (Some(Palette::default()), None);
        if self.serves() {
            self.later(routing::front_program(), |g, front| g.front = front.ok().flatten());
        }
    }

    fn actions(&self) -> Vec<Action> {
        let mut all = vec![
            act("Paste & Download", "Uses the link you copied", Gui::paste_and_download),
            act(if self.prefs.slow { "Turn off Slow Mode" } else { "Turn on Slow Mode" }, "Caps all downloads together", |g| g.save_app(|p| p.slow = !p.slow)),
        ];
        let done = |d: &&Download| d.state == State::Done && d.path.as_ref().is_some_and(|p| archiver::is_archive(p));
        if let Some(d) = self.downloads.iter().rev().find(done) {
            let path = d.path.clone().unwrap();
            all.push(act("Extract Latest Download", &d.name, |g| {
                g.page = Page::Downloads;
                g.unpack(path);
            }));
        }
        all.push(act("Pause all downloads", "", |g| g.each(State::Running)));
        all.push(act("Resume all downloads", "", |g| g.each(State::Paused)));
        all.extend(PAGES.map(|(page, name, _)| act(format!("Go to {name}"), "", move |g| g.page = page)));
        for a in self.adapters.iter() {
            let (id, on) = (a.adapter.id.clone(), a.prefs.enabled);
            let action = act(format!("{} {}", if on { "Turn off" } else { "Turn on" }, label(a)), "", move |g| g.save_adapter(&id, |p| p.enabled = !on));
            all.push(Action { color: Some(color(&a.prefs.color)), ..action });
        }
        if let Some(r) = self.routing.as_ref().filter(|r| r.service == "on") {
            for a in self.adapters.iter() {
                let Some(front) = self.front.clone() else { break };
                let (id, hint) = (a.adapter.id.clone(), program_name(&front).to_owned());
                let action = act(format!("Pin Active Game to {}", label(a)), hint, move |g| {
                    g.save_rule(&front, |r| (r.adapter, r.group, r.game) = (id, None, true));
                    g.page = Page::Routing;
                });
                all.push(Action { color: Some(color(&a.prefs.color)), ..action });
            }
            all.push(act(if r.config.on { "Turn off App Routing" } else { "Turn on App Routing" }, "", |g| g.save_routing(|c| c.on = !c.on)));
            all.push(act(if r.config.qos { "Turn off Quality of Service" } else { "Turn on Quality of Service" }, "", |g| g.save_routing(|c| c.qos = !c.qos)));
            for p in &r.config.profiles {
                let setup = p.setup.clone();
                all.push(act(format!("Use profile {}", p.name), "App Routing", |g| g.save_routing(|c| c.setup = setup)));
            }
        }
        for d in self.downloads.iter() {
            let id = d.id;
            all.push(act(&d.name, "Download", move |g| (g.page, g.open) = (Page::Downloads, Some((id, Instant::now())))));
        }
        all
    }

    fn palette(&mut self, ctx: &Context) {
        let Some(mut p) = self.palette.take() else { return };
        let mut found: Vec<(usize, Action)> = self.actions().into_iter().filter_map(|a| Some((score(&p.query, &a.name)?, a))).collect();
        found.sort_by_key(|f| f.0);
        found.truncate(50);
        let (mut run, mut close) = (None, false);
        let moved = ctx.input_mut(|i| i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown) + found.len() * 9 - i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp).min(found.len() * 9));
        let steps = moved != found.len() * 9;
        if !found.is_empty() {
            p.at = (p.at.min(found.len() - 1) + moved) % found.len();
        }
        if ctx.input(|i| i.key_pressed(Key::Enter)) && !found.is_empty() {
            run = Some(p.at);
        }
        let id = Id::unique("palette");
        let window = Modal::new(id).area(Modal::default_area(id).anchor(Align2::CENTER_TOP, [0.0, 96.0])).backdrop_color(Color32::from_black_alpha(128)).frame(menu_frame().inner_margin(0)).show(ctx, |ui| {
            ui.set_width(560.0);
            let (top, _) = ui.allocate_exact_size(vec2(560.0, 44.0), Sense::hover());
            let hint = "Search actions, downloads and connections";
            let r = Field { hint, label: hint, ..Default::default() }.inside(ui, id.with("query"), &mut p.query, top.shrink2(vec2(16.0, 0.0)));
            r.request_focus();
            if r.changed() {
                p.at = 0;
            }
            hline(ui, top.x_range(), top.bottom());
            Frame::new().inner_margin(6).show(ui, |ui| {
                ScrollArea::vertical().max_height(308.0).auto_shrink([false, true]).show(ui, |ui| {
                    for (i, (_, a)) in found.iter().enumerate() {
                        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
                        r.widget_info(|| WidgetInfo::selected(Role::ListItem, true, i == p.at, &a.name));
                        if r.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                            p.at = i;
                        }
                        if i == p.at {
                            ui.painter().rect_filled(rect, 6.0, HOVER);
                            if steps {
                                r.scroll_to_me(None);
                            }
                        }
                        let mut inner = rect.shrink2(vec2(10.0, 0.0));
                        if let Some(c) = a.color {
                            dot(ui, pos2(inner.left() + 4.0, inner.center().y), c);
                            inner.min.x += 18.0;
                        }
                        let hint = t(&a.hint).size(12.0).dim().paint(ui, Rect::from_min_max(pos2(inner.center().x, inner.top()), inner.max), Align::Max);
                        t(&a.name).paint(ui, Rect::from_min_max(inner.min, pos2(hint.left() - 10.0, inner.bottom())), Align::Min);
                        if r.clicked() {
                            run = Some(i);
                        }
                    }
                    if found.is_empty() {
                        ui.add_space(16.0);
                        t(format!("  Nothing matches \"{}\".", p.query)).dim().show(ui);
                        ui.add_space(16.0);
                    }
                });
            });
            rule(ui);
            Frame::new().inner_margin(egui::Margin::symmetric(16, 8)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (keys, what) in [(&["↑", "↓"][..], "Move"), (&["Enter"], "Run"), (&["Esc"], "Close")] {
                        keys.iter().for_each(|k| kbd(ui, k));
                        t(what).size(12.0).dim().show(ui);
                        ui.add_space(10.0);
                    }
                });
            });
        });
        close |= window.should_close();
        if let Some(i) = run {
            (found.swap_remove(i).1.run)(self);
        } else if !close {
            self.palette = Some(p);
        }
    }

    /// The window has no frame of Windows, so its edges are found here.
    fn edges(&self, ui: &Ui, all: Rect) {
        let (at, pressed, large) = ui.input(|i| (i.pointer.hover_pos(), i.pointer.primary_pressed(), i.viewport().maximized.unwrap_or(false)));
        let Some(p) = at.filter(|p| !large && all.contains(*p)) else { return };
        let near = |d: f32| d < 5.0;
        let (n, s, w, e) = (near(p.y - all.top()), near(all.bottom() - p.y), near(p.x - all.left()), near(all.right() - p.x));
        let (way, cursor) = match (n, s, w, e) {
            (true, _, true, _) => (ResizeDirection::NorthWest, CursorIcon::ResizeNwSe),
            (true, _, _, true) => (ResizeDirection::NorthEast, CursorIcon::ResizeNeSw),
            (_, true, true, _) => (ResizeDirection::SouthWest, CursorIcon::ResizeNeSw),
            (_, true, _, true) => (ResizeDirection::SouthEast, CursorIcon::ResizeNwSe),
            (true, ..) => (ResizeDirection::North, CursorIcon::ResizeVertical),
            (_, true, ..) => (ResizeDirection::South, CursorIcon::ResizeVertical),
            (_, _, true, _) => (ResizeDirection::West, CursorIcon::ResizeHorizontal),
            (_, _, _, true) => (ResizeDirection::East, CursorIcon::ResizeHorizontal),
            _ => return,
        };
        ui.ctx().set_cursor_icon(cursor);
        if pressed {
            ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(way));
        }
    }

    fn alert(&mut self, ui: &mut Ui, mut rect: Rect) -> Rect {
        if self.problem.is_empty() {
            return rect;
        }
        let words = t(&self.problem).color(BAD);
        let h = words.block(ui, rect.width() - 60.0).size().y.max(28.0) + 9.0;
        let (bar, rest) = rect.split_top_bottom_at_y(rect.top() + h);
        ui.painter().rect_filled(bar, 0.0, SURFACE);
        hline(ui, bar.x_range(), bar.bottom() - 1.0);
        area(ui, Rect::from_min_max(bar.min + vec2(16.0, 8.0), bar.max - vec2(44.0, 0.0)), "problem", down(), |ui| words.select(ui));
        if area(ui, Rect::from_min_max(bar.min, bar.max - vec2(8.0, 0.0)), "dismiss", from_right(), |ui| icon_button(ui, Icon::X, "Dismiss", false)) {
            self.problem.clear();
        }
        rect = rest;
        rect
    }

    fn update_bar(&mut self, ui: &mut Ui, rect: Rect) -> Rect {
        let Some(new) = &self.update else { return rect };
        let (bar, rest) = rect.split_top_bottom_at_y(rect.top() + 48.0);
        ui.painter().rect_filled(bar, 0.0, SURFACE);
        hline(ui, bar.x_range(), bar.bottom() - 1.0);
        let words = format!("NetForge {} is ready.{}", new.version, if self.prefs.auto_update { " It installs when you close NetForge." } else { "" });
        area(ui, Rect::from_min_max(bar.min + vec2(16.0, 15.0), bar.max - vec2(150.0, 0.0)), "update", down(), |ui| t(&words).show(ui));
        if area(ui, Rect::from_min_max(bar.min, bar.max - vec2(16.0, 0.0)), "update now", from_right(), |ui| button("Update now").show(ui)) {
            self.reopen = true;
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }
        rest
    }
}

impl eframe::App for Gui {
    fn logic(&mut self, _: &Context, _: &mut eframe::Frame) {
        self.catch_up();
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        if self.dialog.is_none() {
            self.dialog = Some(rfd::FileDialog::new().set_parent(frame));
        }
        self.draw(ui);
    }

    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        CANVAS.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.app.archives.close();
        if let Some(rt) = self.rt.take() {
            if let Err(e) = rt.block_on(self.app.engine.close()) {
                eprintln!("{e}");
            }
            rt.shutdown_background();
        }
        routing::bye();
        if let Some(new) = self.update.as_ref().filter(|_| self.reopen || self.prefs.auto_update) {
            new.install(self.reopen);
        }
    }
}

impl Gui {
    /// Takes in what the engines told since the last time.
    pub fn catch_up(&mut self) {
        while let Ok(job) = self.news.try_recv() {
            job(self);
        }
    }

    pub fn draw(&mut self, ui: &mut Ui) {
        // The list of programs costs some work, so it is only made while someone looks.
        self.app.routing.watched.store(self.page == Page::Routing && !ui.input(|i| i.viewport().minimized.unwrap_or(false)), Ordering::Relaxed);
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K)) {
            if self.palette.is_some() { self.palette = None } else { self.open_palette() }
        }
        let all = ui.max_rect();
        ui.painter().rect_filled(all, 0.0, CANVAS);
        let (title, rest) = all.split_top_bottom_at_y(all.top() + 52.0);
        let width = ui.ctx().animate_value_with_time(Id::unique("rail width"), if self.narrow { 56.0 } else { 200.0 }, 0.14);
        let (rail, main) = rest.split_left_right_at_x(rest.left() + width);
        let main = self.alert(ui, main);
        let main = self.update_bar(ui, main);
        let layout = down();
        match self.page {
            Page::Downloads => area(ui, main, "downloads", layout, |ui| self.downloads_page(ui)),
            Page::Networks => area(ui, main, "networks", layout, |ui| self.networks_page(ui)),
            Page::Routing => area(ui, main, "routing", layout, |ui| self.routing_page(ui)),
            Page::Archiver => area(ui, main, "archiver", layout, |ui| self.archiver_page(ui)),
            Page::Bridge => area(ui, main, "bridge", layout, |ui| self.bridge_page(ui)),
            Page::Settings => area(ui, main, "settings", layout, |ui| self.settings_page(ui)),
        }
        self.rail(ui, rail);
        self.title_bar(ui, title);
        self.palette(ui.ctx());
        self.edges(ui, all);
    }
}

/// The folder in a path, as people write it.
pub fn folder_of(path: &str) -> &str {
    let name = last(path).len();
    let folder = &path[..path.len() - name];
    if folder.len() > 3 { &folder[..folder.len() - 1] } else { folder }
}

pub fn below(at: Pos2, y: f32) -> Pos2 {
    pos2(at.x, at.y + y)
}
