//! Looks into archives, unpacks them and packs new ones.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use archiver::{Create, Entry, Extract, Format, Listing, Place};
use eframe::egui::{Align, Color32, Id, Margin, Modal, Rect, ScrollArea, Sense, Stroke, StrokeKind, Ui, WidgetInfo, Role, pos2, vec2};

use crate::archives::{self, Opened, Source, Work, look_at};
use crate::format::{last, natural, program_name, size};
use crate::gui::{Gui, folder_of};
use crate::kit::*;
use crate::text;

/// A folder in an archive, with the sums of everything below it.
#[derive(Default)]
struct Folder {
    folders: Vec<String>,
    files: Vec<usize>,
    size: u64,
    packed: u64,
    modified: Option<String>,
}

type Tree = HashMap<String, Folder>;

fn above(path: &str) -> &str {
    path.rfind('\\').map_or("", |i| &path[..i])
}

/// Some archives list their folders and some don't, so they come from the paths.
fn tree_of(entries: &[Entry]) -> Tree {
    fn make(all: &mut Tree, path: &str) {
        if all.contains_key(path) {
            return;
        }
        let mut at = path.to_owned();
        all.insert(at.clone(), Folder::default());
        // Goes up until a folder that is already there.
        loop {
            let up = above(&at).to_owned();
            let known = all.contains_key(&up);
            all.entry(up.clone()).or_default().folders.push(at);
            if known {
                return;
            }
            at = up;
        }
    }
    let mut all = Tree::from([(String::new(), Folder::default())]);
    for (i, e) in entries.iter().enumerate() {
        if e.folder {
            make(&mut all, &e.path);
            all.get_mut(&e.path).unwrap().modified = e.modified.clone();
            continue;
        }
        let mut at = above(&e.path);
        make(&mut all, at);
        all.get_mut(at).unwrap().files.push(i);
        loop {
            let f = all.get_mut(at).unwrap();
            f.size += e.size.unwrap_or(0);
            f.packed += e.packed.unwrap_or(0);
            if at.is_empty() {
                break;
            }
            at = above(at);
        }
    }
    for f in all.values_mut() {
        f.folders.sort_by(|a, b| natural(a, b));
        f.files.sort_by(|a, b| natural(&entries[*a].path, &entries[*b].path));
    }
    all
}

enum Look {
    Reading,
    /// True when the password was wrong.
    Locked(bool),
    Listed(Arc<(Listing, Tree)>),
}

struct Open {
    path: PathBuf,
    password: Option<String>,
    look: Look,
    /// The folder in the archive that is shown.
    at: String,
    to: PathBuf,
}

/// The archive and the files outlive a visit to another page.
#[derive(Default)]
pub struct Desk {
    open: Option<Open>,
    pile: Vec<Source>,
    picked: HashSet<String>,
    pack: Option<Pack>,
}

struct Pack {
    sources: Vec<Source>,
    name: String,
    dir: PathBuf,
    format: Format,
    level: usize,
    threads: u32,
    password: String,
    shown: bool,
    volume: String,
}

const LEVELS: [(&str, u8); 6] = [("Store", 0), ("Fastest", 1), ("Fast", 3), ("Normal", 5), ("Maximum", 7), ("Ultra", 9)];

/// Bytes in each part from a number of megabytes; 0 makes one file, none is an error.
fn volume(text: &str) -> Option<u64> {
    if text.trim().is_empty() {
        return Some(0);
    }
    text.trim().replace(',', ".").parse::<f64>().ok().filter(|m| m.is_finite() && *m >= 0.1).map(|m| (m * 1e6).round() as u64)
}

fn show(path: &std::path::Path) -> String {
    path.display().to_string()
}

const COLUMNS: [(&str, f32, Align); 5] = [("Packed", 76.0, Align::Max), ("Size", 76.0, Align::Max), ("Ratio", 100.0, Align::Min), ("CRC32", 68.0, Align::Min), ("Changed", 124.0, Align::Min)];

impl Gui {
    pub fn load(&mut self, path: PathBuf, password: Option<String>) {
        if self.desk.open.as_ref().is_none_or(|o| o.path != path) {
            self.desk.picked.clear();
            let to = path.parent().unwrap_or(&path).into();
            self.desk.open = Some(Open { path: path.clone(), password: None, look: Look::Reading, at: String::new(), to });
        }
        let open = self.desk.open.as_mut().unwrap();
        (open.look, open.password) = (Look::Reading, password.clone());
        let (app, wanted) = (self.app.clone(), path.clone());
        let work = async move {
            match archives::open(&app, path, password).await? {
                Opened::Locked(wrong) => Ok(Look::Locked(wrong)),
                // Big archives have many entries, so the window doesn't wait for this.
                Opened::Listing(l) => tokio::task::spawn_blocking(move || {
                    let tree = tree_of(&l.entries);
                    Look::Listed(Arc::new((l, tree)))
                }).await.map_err(text),
            }
        };
        self.later(work, move |g, answer| {
            let Some(open) = g.desk.open.as_mut().filter(|o| o.path == wanted) else { return };
            match answer {
                Ok(look) => {
                    open.look = look;
                    g.problem.clear();
                }
                Err(e) => (g.desk.open, g.problem) = (None, e),
            }
        });
    }

    /// A single archive opens. Anything else is to be packed.
    fn take(&mut self, paths: Vec<PathBuf>) {
        let found = look_at(paths);
        if let [one] = &found[..] && one.archive {
            return self.load(one.path.clone(), None);
        }
        if found.is_empty() {
            return;
        }
        if self.desk.open.take().is_some() {
            self.desk.picked.clear();
        }
        for s in found {
            self.desk.picked.insert(show(&s.path));
            if !self.desk.pile.iter().any(|o| o.path == s.path) {
                self.desk.pile.push(s);
            }
        }
    }

    fn choose_files(&self) {
        self.choose(false, "Open an archive, or choose files to pack", None, Gui::take);
    }

    fn extract(&mut self, place: Place, pick: Vec<String>, to: Option<PathBuf>) {
        let Some(o) = &self.desk.open else { return };
        let base = if pick.is_empty() { String::new() } else { o.at.clone() };
        let job = Extract { archive: o.path.clone(), to: to.unwrap_or_else(|| o.to.clone()), place, pick, base, save_space: self.prefs.save_space, batch: archiver::BATCH };
        self.app.archives.start(Work::Extract(job), o.password.clone(), false, false);
    }

    fn picks(&self) -> Vec<String> {
        self.desk.picked.iter().cloned().collect()
    }

    fn start_packing(&mut self, sources: Vec<Source>) {
        let Some(first) = sources.first() else { return };
        let (path, dir) = (show(&first.path), first.path.parent().unwrap_or(&first.path).to_path_buf());
        let name = match &sources[..] {
            [one] if one.folder => last(&path).to_owned(),
            [one] => one.path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            _ => Some(last(folder_of(&path)).to_owned()).filter(|n| !n.is_empty()).unwrap_or("Archive".into()),
        };
        self.desk.pack = Some(Pack { sources, name, dir, format: Format::Seven, level: 3, threads: 0, password: String::new(), shown: false, volume: String::new() });
    }

    pub fn archiver_page(&mut self, ui: &mut Ui) {
        let all = ui.max_rect();
        let (over, dropped) = ui.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>()));
        if !dropped.is_empty() {
            self.take(dropped);
        }
        let listed = self.desk.open.as_ref().is_some_and(|o| matches!(o.look, Look::Listed(_)));
        let sources: Vec<Source> = self.desk.pile.iter().filter(|s| self.desk.picked.contains(&show(&s.path))).cloned().collect();
        let (bar, mut rest) = all.split_top_bottom_at_y(all.top() + 49.0);
        hline(ui, bar.x_range(), bar.bottom() - 1.0);
        area(ui, bar.shrink2(vec2(16.0, 8.0)), "tools", row(), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if button("Extract Here").enabled(listed).show(ui) {
                self.extract(Place::Here, self.picks(), None);
            }
            if button("Extract to Smart Folder").enabled(listed).show(ui) {
                self.extract(Place::Smart, self.picks(), None);
            }
            if button("Compress Selected").enabled(self.desk.open.is_none() && !sources.is_empty()).show(ui) {
                self.start_packing(sources);
            }
            if button("Test Integrity").enabled(listed).show(ui) {
                let o = self.desk.open.as_ref().unwrap();
                self.app.archives.start(Work::Test { archive: o.path.clone() }, o.password.clone(), false, false);
            }
            let on = self.prefs.save_space;
            if chip(ui, "Save space", on, None, false).on_hover_text("Frees the archive bit by bit while it is unpacked, so the disk never holds both. The archive is gone afterwards.").clicked() {
                self.save_app(|p| p.save_space = !on);
            }
        });
        area(ui, bar.shrink2(vec2(16.0, 8.0)), "add", from_right(), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if icon_button(ui, Icon::FolderPlus, "Add a folder to pack", false) {
                self.choose(true, "Choose a folder to pack", None, Gui::take);
            }
            if icon_button(ui, Icon::FilePlus, "Open an archive, or add files to pack", false) {
                self.choose_files();
            }
        });
        let tasks = self.tasks.clone();
        if !tasks.is_empty() {
            let high = (tasks.len() as f32 * 28.0 + 9.0).min(176.0);
            let (upper, lower) = rest.split_top_bottom_at_y(rest.bottom() - high);
            rest = upper;
            ui.painter().rect_filled(lower, 0.0, SURFACE);
            hline(ui, lower.x_range(), lower.top());
            area(ui, Rect::from_min_max(lower.min + vec2(16.0, 4.0), lower.max - vec2(8.0, 4.0)), "tasks", down(), |ui| {
                ScrollArea::vertical().auto_shrink([false; 2]).show_rows(ui, 28.0, tasks.len(), |ui, rows| {
                    for task in tasks.iter().rev().skip(rows.start).take(rows.len()) {
                        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
                        self.task_line(ui, line, task, true);
                    }
                });
            });
        }
        if self.desk.open.is_some() {
            self.opened(ui, rest);
        } else if self.desk.pile.is_empty() {
            area(ui, rest, "empty", down(), |ui| {
                ui.add_space(64.0);
                ui.vertical_centered(|ui| {
                    head("Drop an archive here to look inside").size(15.0).show(ui);
                    ui.add_space(4.0);
                    t("Or drop files and folders to pack them. Opens ZIP, 7z, RAR, TAR, GZ, BZ2, XZ and ZST, also in several parts.").dim().show(ui);
                    ui.add_space(16.0);
                    if button("Choose files").show(ui) {
                        self.choose_files();
                    }
                });
            });
        } else {
            self.pile(ui, rest);
        }
        if over {
            ui.painter().rect_stroke(all.shrink(4.0), 6.0, Stroke::new(1.0, STRONG), StrokeKind::Inside);
        }
        self.pack_window(ui);
    }

    fn pile(&mut self, ui: &mut Ui, rect: Rect) {
        let pile = self.desk.pile.clone();
        area(ui, rect, "pile", down(), |ui| {
            ScrollArea::vertical().auto_shrink([false; 2]).show_rows(ui, 36.0, pile.len(), |ui, rows| {
                for s in &pile[rows] {
                    let path = show(&s.path);
                    let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
                    let r = ui.interact(line, Id::unique(("pile", &path)), Sense::click());
                    let on = self.desk.picked.contains(&path);
                    if ui.rect_contains_pointer(line) {
                        ui.painter().rect_filled(line, 0.0, HOVER);
                    }
                    hline(ui, line.x_range(), line.bottom() - 1.0);
                    let mut gone = false;
                    context(ui, &r, |ui| {
                        if item(ui, Icon::Package, "Pack only this").clicked() {
                            self.start_packing(vec![s.clone()]);
                        }
                        if item(ui, Icon::FolderOpen, "Show in folder").clicked() {
                            self.settle(opener::reveal(&s.path).map_err(text));
                        }
                        if item(ui, Icon::Copy, "Copy path").clicked() {
                            ui.ctx().copy_text(path.clone());
                        }
                        divider(ui);
                        gone = item(ui, Icon::X, "Take off the list").clicked();
                        if item(ui, Icon::ListX, "Clear the list").clicked() {
                            self.desk.pile.clear();
                        }
                    });
                    let mut flip = r.clicked();
                    area(ui, Rect::from_min_max(line.min + vec2(16.0, 0.0), line.max - vec2(8.0, 0.0)), ("pile row", &path), row(), |ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        flip |= checkbox(ui, on, &format!("Pack {}", last(&path)));
                        let (r, _) = ui.allocate_exact_size(vec2(15.0, 20.0), Sense::hover());
                        paint_icon(ui, if s.folder { Icon::Folder } else { Icon::File }, r.center(), 15.0, DIM);
                        let name = t(last(&path)).medium();
                        let (r, _) = ui.allocate_exact_size(vec2(name.width(ui).min(line.width() * 0.5), 20.0), Sense::hover());
                        name.paint(ui, r, Align::Min);
                        let (r, _) = ui.allocate_exact_size(vec2((ui.available_width() - 132.0).max(0.0), 20.0), Sense::hover());
                        t(folder_of(&path)).dim().paint(ui, r, Align::Min);
                        let (r, _) = ui.allocate_exact_size(vec2(80.0, 20.0), Sense::hover());
                        num(if s.folder { "Folder".into() } else { size(s.size) }).dim().paint(ui, r, Align::Max);
                        gone |= icon_button(ui, Icon::X, &format!("Take {} off the list", last(&path)), false);
                    });
                    if gone {
                        self.desk.pile.retain(|x| x.path != s.path);
                    } else if flip {
                        self.toggle(&path);
                    }
                }
            });
        });
    }

    fn toggle(&mut self, path: &str) {
        if !self.desk.picked.remove(path) {
            self.desk.picked.insert(path.into());
        }
    }

    fn go_to(&mut self, path: &str) {
        self.desk.picked.clear();
        if let Some(o) = &mut self.desk.open {
            o.at = path.into();
        }
    }

    fn opened(&mut self, ui: &mut Ui, rect: Rect) {
        let o = self.desk.open.as_ref().unwrap();
        let (path, at, to) = (show(&o.path), o.at.clone(), show(&o.to));
        let listed = if let Look::Listed(l) = &o.look { Some(l.clone()) } else { None };
        let locked = if let Look::Locked(wrong) = o.look { Some(wrong) } else { None };
        let (bar, rest) = rect.split_top_bottom_at_y(rect.top() + 37.0);
        hline(ui, bar.x_range(), bar.bottom() - 1.0);
        let inner = Rect::from_min_max(bar.min + vec2(16.0, 0.0), bar.max - vec2(8.0, 0.0));
        let right = area(ui, inner, "close", from_right(), |ui| {
            if icon_button(ui, Icon::X, "Close the archive", false) {
                self.desk.open = None;
                self.desk.picked.clear();
            }
            let words = t(format!("Unpacks into {to}"));
            let (r, hover) = ui.allocate_exact_size(vec2(words.width(ui).min(320.0), 24.0), Sense::click());
            hover.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Unpacks into {to}")));
            words.color(if hover.hovered() { MAIN } else { DIM }).paint(ui, r, Align::Max);
            if hover.on_hover_text(format!("{to}\nClick to choose another folder")).clicked() {
                self.choose(true, "Unpack into", None, |g, mut p| if let Some(o) = &mut g.desk.open { o.to = p.remove(0) });
            }
            ui.min_rect().left()
        });
        area(ui, Rect::from_min_max(inner.min, pos2(right - 12.0, inner.bottom())), "where", row(), |ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            if icon_button(ui, Icon::ArrowUp, "Up one folder", false) {
                self.go_to(above(&at));
            }
            t(last(&path)).medium().show(ui);
            if !at.is_empty() {
                t(format!("\\ {}", at.replace('\\', " \\ "))).dim().show(ui);
            }
            if let Some(l) = &listed {
                num(format!("{} {}", l.0.kind, size(l.1[""].size))).dim().show(ui);
                if l.0.started {
                    t("Partly unpacked. Extract to go on").color(WARN).show(ui);
                }
                if l.0.damaged {
                    t("Damaged, so files may be missing").color(WARN).show(ui);
                }
            }
        });
        if let Some(wrong) = locked {
            area(ui, rest, "unlock", down(), |ui| {
                ui.add_space(64.0);
                ui.vertical_centered(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    paint_icon(ui, Icon::Lock, r.center(), 20.0, DIM);
                    ui.add_space(12.0);
                    t(if wrong { "That password is wrong." } else { "This archive hides even its file names." }).color(if wrong { WARN } else { MAIN }).show(ui);
                    ui.add_space(12.0);
                });
                let middle = Rect::from_center_size(pos2(rest.center().x, ui.cursor().top() + 16.0), vec2(310.0, 32.0));
                if let Some(p) = area(ui, middle, "password", row(), |ui| self.password(ui, Id::unique("archive password"), "Password", 224.0, 32.0)) {
                    self.load(PathBuf::from(&path), Some(p));
                }
            });
        }
        let Some(l) = listed else {
            if locked.is_none() {
                t("Reading the archive…").dim().paint(ui, Rect::from_min_size(rest.min + vec2(0.0, 32.0), vec2(rest.width(), 20.0)), Align::Center);
            }
            return;
        };
        let (tree, files) = rest.split_left_right_at_x(rest.left() + 224.0);
        ui.painter().vline(tree.right() - 0.5, tree.y_range(), Stroke::new(1.0, SUBTLE));
        area(ui, tree.shrink(8.0), "folders", down(), |ui| {
            ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| self.branch(ui, &l.1, "", program_name(&path), &at, 0));
        });
        area(ui, files, "files", down(), |ui| self.files(ui, &l, &at));
    }

    fn branch(&mut self, ui: &mut Ui, tree: &Tree, path: &str, name: &str, at: &str, depth: usize) {
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
        let here = at == path;
        if ui.is_rect_visible(rect) {
            r.widget_info(|| WidgetInfo::selected(Role::ListItem, true, here, name));
            if here {
                ui.painter().rect_filled(rect, 6.0, HOVER);
            }
            let tone = if here || r.hovered() { MAIN } else { DIM };
            let x = rect.left() + 8.0 + depth as f32 * 14.0;
            paint_icon(ui, Icon::Folder, pos2(x + 7.0, rect.center().y), 14.0, tone);
            t(name).color(tone).paint(ui, Rect::from_min_max(pos2(x + 22.0, rect.top()), rect.max), Align::Min);
        }
        if r.clicked() {
            self.go_to(path);
        }
        let open = path.is_empty() || here || at.strip_prefix(path).is_some_and(|rest| rest.starts_with('\\'));
        if open && let Some(f) = tree.get(path) {
            for child in &f.folders {
                self.branch(ui, tree, child, last(child), at, depth + 1);
            }
        }
    }

    fn files(&mut self, ui: &mut Ui, l: &(Listing, Tree), at: &str) {
        let Some(here) = l.1.get(at) else { return };
        let count = here.folders.len() + here.files.len();
        let wide = ui.available_width();
        let fixed: f32 = COLUMNS.iter().map(|c| c.1 + 16.0).sum();
        // In a narrow window the last columns go first.
        let shown = if wide > fixed + 200.0 { 5 } else if wide > fixed { 3 } else { 2 };
        let fixed: f32 = COLUMNS[..shown].iter().map(|c| c.1 + 16.0).sum();
        let path_of = |i: usize| here.folders.get(i).unwrap_or_else(|| &l.0.entries[here.files[i - here.folders.len()]].path);
        let (top, _) = ui.allocate_exact_size(vec2(wide, 33.0), Sense::hover());
        hline(ui, top.x_range(), top.bottom() - 1.0);
        let full = count > 0 && self.desk.picked.len() == count;
        if area(ui, Rect::from_min_max(top.min + vec2(16.0, 0.0), top.max), "all", row(), |ui| checkbox(ui, full, "Select everything here")) {
            self.desk.picked = if full { HashSet::new() } else { (0..count).map(|i| path_of(i).clone()).collect() };
        }
        t("Name").size(12.0).dim().paint(ui, Rect::from_min_max(top.min + vec2(44.0, 0.0), top.max), Align::Min);
        let mut x = top.right() - fixed;
        for (name, w, align) in &COLUMNS[..shown] {
            t(*name).size(12.0).dim().paint(ui, Rect::from_min_size(pos2(x, top.top()), vec2(*w, 33.0)), *align);
            x += w + 16.0;
        }
        if count == 0 {
            ui.add_space(32.0);
            ui.vertical_centered(|ui| t("This folder is empty.").dim().show(ui));
        }
        ScrollArea::vertical().id_salt(("entries", at)).auto_shrink([false; 2]).show_rows(ui, 32.0, count, |ui, rows| {
            for i in rows {
                let path = path_of(i);
                let (bytes, packed, crc, modified, mark) = match i.checked_sub(here.folders.len()) {
                    None => (Some(l.1[path].size), Some(l.1[path].packed), None, l.1[path].modified.as_deref(), ""),
                    Some(k) => {
                        let e = &l.0.entries[here.files[k]];
                        (e.size, e.packed, e.crc.as_deref(), e.modified.as_deref(), if e.link { "Link" } else if e.encrypted { "Locked" } else { "" })
                    }
                };
                let folder = i < here.folders.len();
                let (line, _) = ui.allocate_exact_size(vec2(wide, 32.0), Sense::hover());
                let r = ui.interact(line, Id::unique(("entry", path)), Sense::click());
                let on = self.desk.picked.contains(path);
                r.widget_info(|| WidgetInfo::selected(Role::ListItem, true, on, last(path)));
                let fill = if ui.rect_contains_pointer(line) { HOVER } else if on { ELEVATED } else { Color32::TRANSPARENT };
                ui.painter().rect_filled(line, 0.0, fill);
                hline(ui, line.x_range(), line.bottom() - 1.0);
                self.entry_menu(ui, &r, path, folder, on);
                let flip = area(ui, Rect::from_min_max(line.min + vec2(16.0, 0.0), line.max), ("pick", path), row(), |ui| checkbox(ui, on, &format!("Select {}", last(path))));
                let mut name = Rect::from_min_max(line.min + vec2(44.0, 0.0), pos2(line.right() - fixed - 16.0, line.bottom()));
                let mut enter = r.double_clicked() && folder;
                if folder {
                    paint_icon(ui, Icon::Folder, pos2(name.left() + 7.0, name.center().y), 14.0, DIM);
                    name.min.x += 22.0;
                    let words = t(last(path)).paint(ui, name, Align::Min);
                    let link = hand(ui.interact(words, r.id.with("open"), Sense::click()));
                    if link.hovered() {
                        ui.painter().hline(words.x_range(), words.bottom() - 3.0, Stroke::new(1.0, MAIN));
                    }
                    enter |= link.clicked();
                } else {
                    let end = t(last(path)).paint(ui, name, Align::Min).right();
                    t(mark).size(12.0).dim().paint(ui, Rect::from_min_max(pos2((end + 8.0).min(name.right()), name.top()), name.max), Align::Min);
                }
                if enter {
                    self.go_to(path);
                } else if flip || r.clicked() {
                    self.toggle(path);
                }
                // In a 7z many files share one block, so only the first of them has a packed size.
                let ratio = bytes.zip(packed).filter(|(b, p)| *b > 0 && *p > 0).map(|(b, p)| (p as f32 / b as f32 * 100.0).round().min(100.0));
                let values = [packed.filter(|p| *p > 0).map_or("–".into(), size), bytes.map_or("–".into(), size), ratio.map_or("–".into(), |r| format!("{r}%")), crc.unwrap_or("–").into(), modified.and_then(|m| m.get(..16)).unwrap_or("–").to_owned()];
                let mut x = line.right() - fixed;
                for (k, (_, w, align)) in COLUMNS[..shown].iter().enumerate() {
                    let mut cell = Rect::from_min_size(pos2(x, line.top()), vec2(*w, 31.0));
                    if let Some(r) = ratio.filter(|_| k == 2) {
                        let bar = Rect::from_min_size(pos2(x, cell.center().y - 2.0), vec2(56.0, 4.0));
                        ui.painter().rect_filled(bar, 0.0, if fill == HOVER { STRONG } else { HOVER });
                        ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(56.0 * r / 100.0, 4.0)), 0.0, DIM);
                        cell.min.x += 64.0;
                    }
                    num(&values[k]).color(if k == 1 { MAIN } else { DIM }).paint(ui, cell, *align);
                    x += w + 16.0;
                }
            }
        });
    }

    fn entry_menu(&mut self, ui: &Ui, on: &eframe::egui::Response, path: &str, folder: bool, picked: bool) {
        context(ui, on, |ui| {
            // A click on one of several picked rows means all of them.
            let all = if picked { self.picks() } else { vec![path.to_owned()] };
            let many = if all.len() > 1 { format!(" {} items", all.len()) } else { String::new() };
            if folder && item(ui, Icon::FolderOpen, "Open").clicked() {
                self.go_to(path);
            }
            if item(ui, Icon::ArchiveRestore, &format!("Extract{many}")).clicked() {
                self.extract(Place::Here, all.clone(), None);
            }
            if item(ui, Icon::FolderInput, &format!("Extract{many} to…")).clicked() {
                self.choose(true, "Unpack into", None, |g, mut to| g.extract(Place::Here, all, Some(to.remove(0))));
            }
            divider(ui);
            if item(ui, Icon::ListChecks, if picked { "Unselect" } else { "Select" }).clicked() {
                self.toggle(path);
            }
            if item(ui, Icon::Copy, "Copy name").clicked() {
                ui.ctx().copy_text(last(path).into());
            }
        });
    }

    fn pack_window(&mut self, ui: &mut Ui) {
        let Some(mut p) = self.desk.pack.take() else { return };
        let (mut start, mut cancel, mut folder) = (false, false, false);
        let tar = matches!(p.format, Format::TarZst | Format::TarGz);
        let split = if tar { Some(0) } else { volume(&p.volume) };
        let window = Modal::new(Id::unique("pack")).backdrop_color(Color32::from_black_alpha(128)).frame(menu_frame().inner_margin(Margin::same(16))).show(ui.ctx(), |ui| {
            ui.set_width(446.0);
            ui.spacing_mut().item_spacing.y = 12.0;
            head(format!("Pack {}", if let [one] = &p.sources[..] { last(&show(&one.path)).to_owned() } else { format!("{} items", p.sources.len()) })).size(15.0).show(ui);
            let line = |ui: &mut Ui, name: &str, add: &mut dyn FnMut(&mut Ui)| {
                let (r, _) = ui.allocate_exact_size(vec2(446.0, 32.0), Sense::hover());
                t(name).paint(ui, r, Align::Min);
                area(ui, Rect::from_min_max(r.min + vec2(142.0, 0.0), r.max), name, row(), add);
            };
            line(ui, "Name", &mut |ui| {
                Field { label: "Name", ..Default::default() }.show(ui, Id::unique("pack name"), &mut p.name, vec2(304.0, 32.0));
            });
            line(ui, "Folder", &mut |ui| {
                let (r, hover) = ui.allocate_exact_size(vec2(304.0, 32.0), Sense::click());
                hover.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Folder {}", show(&p.dir))));
                ui.painter().rect(r, 6.0, ELEVATED, Stroke::new(1.0, if hover.hovered() { STRONG } else { SUBTLE }), StrokeKind::Inside);
                t(show(&p.dir)).paint(ui, r.shrink2(vec2(9.0, 0.0)), Align::Min);
                folder = hover.on_hover_text(show(&p.dir)).clicked();
            });
            line(ui, "Format", &mut |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (f, name) in [(Format::Seven, ".7z"), (Format::Zip, ".zip"), (Format::TarZst, ".tar.zst"), (Format::TarGz, ".tar.gz")] {
                    if chip(ui, name, p.format == f, Some(73.0), true).clicked() {
                        p.format = f;
                    }
                }
            });
            line(ui, "Compression", &mut |ui| {
                if let Some(l) = slider(ui, 212.0, p.level, 5, "Compression") {
                    p.level = l;
                }
                let (r, _) = ui.allocate_exact_size(vec2(84.0, 20.0), Sense::hover());
                t(LEVELS[p.level].0).paint(ui, r, Align::Max);
            });
            line(ui, "Threads", &mut |ui| {
                let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
                let mut names = vec![format!("All ({cores})")];
                names.extend((1..=cores).map(|n| n.to_string()));
                if let Some(i) = select(ui, vec2(304.0, 32.0), crate::kit::Look::Number, &names[(p.threads as usize).min(cores)], "Threads", true, &names) {
                    p.threads = i as u32;
                }
            });
            line(ui, "Password", &mut |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let mut none = String::new();
                let hint = if tar { "Only for 7z and ZIP" } else { "None. Encrypts with AES-256" };
                Field { hint, label: "Password", secret: !p.shown, enabled: !tar, ..Default::default() }.show(ui, Id::unique("pack password"), if tar { &mut none } else { &mut p.password }, vec2(232.0, 32.0));
                if button(if p.shown { "Hide" } else { "Show" }).enabled(!tar).show(ui) {
                    p.shown = !p.shown;
                }
            });
            if !tar && !p.password.is_empty() {
                let (r, _) = ui.allocate_exact_size(vec2(446.0, 40.0), Sense::hover());
                area(ui, Rect::from_min_max(r.min + vec2(142.0, 0.0), r.max), "warning", down(), |ui| {
                    t(format!("{} Nobody can recover a lost password.", if p.format == Format::Seven { "Hides the file names too." } else { "The file names stay visible. 7z hides them." })).size(12.0).dim().wrap(ui);
                });
            }
            line(ui, "Split into parts", &mut |ui| {
                let mut none = String::new();
                Field { hint: if tar { "Only for 7z and ZIP" } else { "One file" }, label: "Megabytes in each part", mono: true, enabled: !tar, limit: 9, ..Default::default() }.show(ui, Id::unique("pack volume"), if tar { &mut none } else { &mut p.volume }, vec2(238.0, 32.0));
                t("MB each").dim().show(ui);
            });
            if split.is_none() {
                t("A part needs at least 0.1 MB.").color(BAD).show(ui);
            }
            ui.with_layout(from_right(), |ui| {
                start = button("Pack").enabled(split.is_some() && !p.name.trim().is_empty()).show(ui);
                cancel = button("Cancel").show(ui);
            });
        });
        if start {
            let job = Create { sources: p.sources.iter().map(|s| s.path.clone()).collect(), dir: p.dir, name: p.name.trim().into(), format: p.format, level: LEVELS[p.level].1, threads: p.threads, volume: split.unwrap_or(0) };
            self.app.archives.start(Work::Create(job), Some(p.password).filter(|w| !tar && !w.is_empty()), false, false);
            self.desk.pile.clear();
            self.desk.picked.clear();
            return;
        }
        if cancel || window.should_close() {
            return;
        }
        if folder {
            self.choose(true, "Save the archive in", None, |g, mut d| if let Some(p) = &mut g.desk.pack { p.dir = d.remove(0) });
        }
        self.desk.pack = Some(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_from_the_paths() {
        let file = |path: &str, size| Entry { path: path.into(), size: Some(size), packed: Some(1), ..Default::default() };
        let folder = Entry { path: r"a\b".into(), folder: true, modified: Some("now".into()), ..Default::default() };
        let tree = tree_of(&[file(r"a\b\c\d\10.txt", 5), file(r"a\b\c\d\9.txt", 1), folder, file("top.txt", 2), file(r"z\x", 1)]);
        assert_eq!((tree[""].folders.clone(), tree[""].files.len(), tree[""].size), (vec!["a".to_owned(), "z".to_owned()], 1, 9));
        assert_eq!((tree["a"].folders.clone(), tree["a"].size, tree[r"a\b"].modified.as_deref()), (vec![r"a\b".to_owned()], 6, Some("now")));
        assert_eq!((tree[r"a\b\c"].folders.clone(), tree[r"a\b\c\d"].files.clone()), (vec![r"a\b\c\d".to_owned()], vec![1, 0]));
        assert_eq!(tree.len(), 6);
    }

    #[test]
    fn reads_the_size_of_parts() {
        assert_eq!([volume(""), volume("0,5"), volume("0.05"), volume("x")], [Some(0), Some(500_000), None, None]);
    }
}
