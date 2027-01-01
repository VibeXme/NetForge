//! The page with the connections and all downloads.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use dl_engine::{Quality, State, View};
use eframe::egui::{Align, Id, Rect, ScrollArea, Sense, Stroke, Ui, WidgetInfo, Role, pos2, vec2};

use crate::archives::{Stage, TaskView};
use crate::charts::{chunk_bar, chunk_map, map_columns, sparkline, stacked_area};
use crate::format::{color, kind, label, ping, quality, size, speed, time};
use crate::gui::{Gui, Page, below};
use crate::kit::*;
use crate::{AdapterView, text};

fn over_budget(a: &AdapterView) -> bool {
    a.prefs.budget.as_ref().is_some_and(|b| b.stop && a.used >= b.bytes)
}

fn percent(d: &View) -> Option<u64> {
    match d.size {
        _ if d.state == State::Done => Some(100),
        Some(s) if s > 0 => Some((d.done * 100 / s).min(99)),
        _ => None,
    }
}

fn status(d: &View) -> &'static str {
    match (d.stage, d.state) {
        (Some("game"), State::Running) => "Waiting until your game ends",
        (Some("checking"), _) => "Checking the checksum",
        (Some("joining"), _) => "Joining picture and sound",
        (_, State::Queued) => "Waiting",
        (_, State::Running) => if d.done > 0 { "" } else { "Connecting" },
        (_, State::Paused) => "Paused",
        (_, State::Done) => if d.options.checksum.is_some() { "Checksum matches" } else { "Finished" },
        (_, State::Failed) => "Failed",
    }
}

fn cells(d: &View) -> String {
    let moving = d.state == State::Running && d.stage.is_none() && d.bps > 0;
    let nics = d.speeds.values().filter(|s| **s > 0).count();
    let mut all = vec![match d.size {
        Some(s) if d.state != State::Done => format!("{} / {}", size(d.done), size(s)),
        s => size(s.unwrap_or(d.done)),
    }];
    if let Some(p) = percent(d).filter(|_| d.state != State::Done) {
        all.push(format!("{p}%"));
    }
    if !status(d).is_empty() {
        all.push(status(d).into());
    }
    if moving {
        all.push(speed(d.bps));
    }
    if nics > 1 {
        all.push(format!("{nics} NICs"));
    }
    if let Some(s) = d.size.filter(|_| moving) {
        all.push(format!("{} left", time(s.saturating_sub(d.done) as f64 * 8.0 / d.bps as f64)));
    }
    all.join("  ")
}

impl Gui {
    pub fn downloads_page(&mut self, ui: &mut Ui) {
        let dropped: Vec<_> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().display().to_string()).collect());
        for file in dropped {
            self.start(file, None);
        }
        let all = ui.max_rect();
        let list = self.downloads.clone();
        let shown = self.open.and_then(|(id, since)| Some((list.iter().find(|d| d.id == id)?, since)));
        let (left, right) = all.split_left_right_at_x(all.right() - if shown.is_some() { 368.0 } else { 0.0 });
        let bottom = self.connections(ui, left);
        area(ui, Rect::from_min_max(pos2(left.left(), bottom), left.max), "list", down(), |ui| {
            ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                if list.is_empty() {
                    ui.add_space(64.0);
                    ui.vertical_centered(|ui| {
                        head("No downloads yet").size(15.0).show(ui);
                        ui.add_space(4.0);
                        t("Paste a link to a file, folder, video or torrent at the top, then press Enter.").dim().show(ui);
                    });
                }
                for d in list.iter().rev() {
                    self.download(ui, d);
                }
                let rest = (ui.clip_rect().bottom() - ui.cursor().top()).max(0.0);
                let (_, empty) = ui.allocate_exact_size(vec2(ui.available_width(), rest), Sense::hover());
                context(ui, &empty, |ui| {
                    if item(ui, Icon::ClipboardPaste, "Paste & download").clicked() {
                        self.paste_and_download();
                    }
                    if item(ui, Icon::Pause, "Pause all downloads").clicked() {
                        self.each(State::Running);
                    }
                    if item(ui, Icon::Play, "Resume all downloads").clicked() {
                        self.each(State::Paused);
                    }
                });
            });
        });
        if let Some((d, since)) = shown {
            // Slides in over 160 ms.
            let rest = (1.0 - since.elapsed().as_secs_f32() / 0.16).max(0.0).powi(3);
            if rest > 0.0 {
                ui.ctx().request_repaint();
            }
            self.inspector(ui, right.translate(vec2(16.0 * rest, 0.0)), d);
        }
    }

    /// Returns where the list begins.
    fn connections(&mut self, ui: &mut Ui, at: Rect) -> f32 {
        let button = Rect::from_min_size(at.min + vec2(16.0, 8.0), vec2(110.0, 24.0));
        let r = ui.interact(button, Id::unique("connections"), Sense::click());
        r.widget_info(|| WidgetInfo::selected(Role::Button, true, self.connections, "Connections"));
        let tone = if r.hovered() { MAIN } else { DIM };
        paint_icon(ui, if self.connections { Icon::ChevronDown } else { Icon::ChevronRight }, pos2(button.left() + 7.0, button.center().y), 14.0, tone);
        t("Connections").size(12.0).color(tone).paint(ui, Rect::from_min_max(button.min + vec2(18.0, 0.0), button.max), Align::Min);
        if r.clicked() {
            self.connections = !self.connections;
        }
        let mut y = button.bottom();
        if self.connections {
            y += 4.0;
            let list = self.adapters.clone();
            let (n, w) = columns(at.width() - 32.0, 216.0, 8.0);
            for (i, a) in list.iter().enumerate() {
                let corner = pos2(at.left() + 16.0 + (i % n) as f32 * (w + 8.0), y + (i / n) as f32 * 90.0);
                self.connection(ui, Rect::from_min_size(corner, vec2(w, 82.0)), a);
            }
            if list.is_empty() {
                t("No connection found. Plug in a cable or join a Wi-Fi network.").dim().paint(ui, Rect::from_min_size(pos2(button.left(), y), vec2(at.width() - 32.0, 20.0)), Align::Min);
                y += 24.0;
            }
            y += list.len().div_ceil(n) as f32 * 90.0 - 4.0;
        }
        y += 8.0;
        hline(ui, at.x_range(), y);
        y + 1.0
    }

    fn connection(&mut self, ui: &mut Ui, rect: Rect, a: &AdapterView) {
        card(ui, rect);
        let r = ui.interact(rect, Id::unique(("connection", &a.adapter.id)), Sense::click());
        self.adapter_menu(ui, &r, a);
        let on = a.prefs.enabled;
        let tone = if on { color(&a.prefs.color) } else { IDLE };
        let inner = rect.shrink2(vec2(12.0, 8.0));
        let (top, rest) = inner.split_top_bottom_at_y(inner.top() + 20.0);
        // The pulse follows the live data, as an endless animation would redraw the window 60 times a second.
        let dark = on && a.rx_bps > 800_000 && self.received.get(&a.adapter.id).is_some_and(|_| ui.input(|i| i.time) as u64 % 2 == 1);
        let light = if a.adapter.is_online() { tone } else { IDLE };
        dot(ui, pos2(top.left() + 4.0, top.center().y), if dark { light.gamma_multiply(0.35) } else { light });
        head(label(a)).paint(ui, Rect::from_min_max(top.min + vec2(16.0, 0.0), top.max - vec2(36.0, 0.0)), Align::Min);
        if area(ui, top, ("use", &a.adapter.id), from_right(), |ui| switch(ui, on, &format!("Use {} for downloads", label(a)))) {
            self.save_adapter(&a.adapter.id, |p| p.enabled = !on);
        }
        let line = Rect::from_min_size(below(rest.min, 4.0), vec2(rest.width(), 20.0));
        num(speed(a.rx_bps)).paint(ui, line, Align::Min);
        let (words, tone2) = if self.routing.as_ref().is_some_and(|r| r.reserved.contains(&a.adapter.id)) {
            ("Reserved for Game".into(), OK)
        } else if over_budget(a) {
            ("Budget used up".into(), WARN)
        } else if a.paced {
            ("Making room".into(), DIM)
        } else {
            (ping(a.health.rtt_ms), DIM)
        };
        num(words).color(tone2).paint(ui, line, Align::Max);
        sparkline(ui, Rect::from_min_size(pos2(rest.left(), line.bottom()), vec2(rest.width(), 20.0)), self.received.get(&a.adapter.id), None, tone);
    }

    pub fn adapter_menu(&mut self, ui: &Ui, on: &eframe::egui::Response, a: &AdapterView) {
        context(ui, on, |ui| {
            let id = &a.adapter.id;
            let used = a.prefs.enabled;
            if item(ui, if used { Icon::PowerOff } else { Icon::Power }, if used { "Don't use for downloads" } else { "Use for downloads" }).clicked() {
                self.save_adapter(id, |p| p.enabled = !used);
            }
            if self.serves() {
                let c = self.routing.as_ref().unwrap().config.setup.clone();
                let (first, games) = (c.default.as_ref() == Some(id), c.priority.as_ref() == Some(id));
                if item(ui, Icon::Globe, if first { "Stop being the default connection" } else { "Make it the default connection" }).clicked() {
                    self.save_routing(|c| c.setup.default = (!first).then(|| id.clone()));
                }
                if item(ui, Icon::Gamepad2, if games { "Stop being the priority connection" } else { "Make it the priority connection" }).clicked() {
                    self.save_routing(|c| c.setup.priority = (!games).then(|| id.clone()));
                }
            }
            divider(ui);
            if let Some(ip) = a.adapter.ipv4.first() && item(ui, Icon::Copy, "Copy the IP address").clicked() {
                ui.ctx().copy_text(ip.to_string());
            }
            if let Some(ip) = a.adapter.gateway && item(ui, Icon::Copy, "Copy the router's address").clicked() {
                ui.ctx().copy_text(ip.to_string());
            }
            if self.page != Page::Networks && item(ui, Icon::Network, "Nickname, colour and limits").clicked() {
                self.page = Page::Networks;
            }
        });
    }

    fn inspect(&mut self, id: i64) {
        self.open = if self.open.is_some_and(|o| o.0 == id) { None } else { Some((id, Instant::now())) };
    }

    fn download(&mut self, ui: &mut Ui, d: &View) {
        let tasks = self.tasks.clone();
        let task = tasks.iter().rev().find(|t| t.kind == "extract" && t.archive.is_some() && t.archive == d.path);
        let width = ui.available_width();
        let error = d.error.as_ref().map(|e| t(e).color(BAD).block(ui, width - 84.0));
        let high = 81.0 + error.as_ref().map_or(0.0, |e| e.size().y + 2.0) + if task.is_some() { 32.0 } else { 0.0 };
        let (rect, _) = ui.allocate_exact_size(vec2(width, high), Sense::hover());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let r = ui.interact(rect, Id::unique(("download", d.id)), Sense::click());
        r.widget_info(|| WidgetInfo::selected(Role::ListItem, true, self.open.is_some_and(|o| o.0 == d.id), &d.name));
        let active = self.open.is_some_and(|o| o.0 == d.id);
        let over = ui.rect_contains_pointer(rect);
        ui.painter().rect_filled(rect, 0.0, fade(ui, r.id, over, if active { ELEVATED } else { CANVAS }, HOVER));
        hline(ui, rect.x_range(), rect.bottom() - 1.0);
        if r.clicked() {
            self.inspect(d.id);
        }
        self.download_menu(ui, &r, d);

        let top = Rect::from_min_size(rect.min + vec2(16.0, 8.0), vec2(width - 32.0, 28.0));
        let badge = Rect::from_min_size(pos2(top.left(), top.center().y - 10.0), vec2(40.0, 20.0));
        ui.painter().rect_stroke(badge, 4.0, Stroke::new(1.0, SUBTLE), eframe::egui::StrokeKind::Inside);
        let kind = match d.options.quality {
            Some(Quality::Audio) => "MP3".into(),
            Some(_) if d.path.is_none() => "VID".into(),
            _ => kind(&d.name),
        };
        num(kind).size(11.0).dim().paint(ui, badge, Align::Center);
        let tools = if over || active || r.has_focus() {
            area(ui, top, ("tools", d.id), from_right(), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if icon_button(ui, Icon::Layers, &format!("Inspect {}", d.name), active) {
                    self.inspect(d.id);
                }
                self.download_buttons(ui, d);
                ui.min_rect().width()
            })
        } else {
            0.0
        };
        let x = top.left() + 52.0;
        let name = Rect::from_min_max(pos2(x, top.top()), pos2(top.right() - tools - 12.0, top.bottom()));
        t(&d.name).medium().paint(ui, name, Align::Min);
        chunk_bar(ui, Rect::from_min_size(pos2(x, top.bottom() + 6.0), vec2(top.right() - x, 4.0)), &d.chunks, |id| self.color(id));
        let line = Rect::from_min_size(pos2(x, top.bottom() + 14.0), vec2(top.right() - x, 20.0));
        num(cells(d)).dim().paint(ui, line, Align::Min);
        let mut y = line.bottom();
        if let Some(e) = error {
            let h = e.size().y;
            ui.painter().galley(pos2(x, y + 2.0), e, BAD);
            y += h + 2.0;
        }
        if let Some(task) = task {
            self.task_line(ui, Rect::from_min_size(pos2(x, y + 4.0), vec2(top.right() - x, 28.0)), task, false);
        }
    }

    /// From right to left.
    fn download_buttons(&mut self, ui: &mut Ui, d: &View) {
        let done = d.state == State::Done;
        let (icon, words) = if done { (Icon::X, format!("Clear {} from the list", d.name)) } else { (Icon::Trash2, format!("Delete {}", d.name)) };
        if icon_button(ui, icon, &words, false) {
            self.remove(d.id);
        }
        if done && let Some(path) = &d.path {
            if icon_button(ui, Icon::FolderOpen, &format!("Show {} in its folder", d.name), false) {
                self.settle(opener::reveal(path).map_err(text));
            }
            if archiver::is_archive(path) && icon_button(ui, Icon::ArchiveRestore, &format!("Extract {}", d.name), false) {
                self.unpack(path.clone());
            }
        }
        match d.state {
            State::Running | State::Queued => if icon_button(ui, Icon::Pause, &format!("Pause {}", d.name), false) { self.pause(d.id) },
            State::Paused => if icon_button(ui, Icon::Play, &format!("Resume {}", d.name), false) { self.resume(d.id) },
            State::Failed => if icon_button(ui, Icon::RotateCw, &format!("Try {} again", d.name), false) { self.resume(d.id) },
            State::Done => {}
        }
    }

    fn download_menu(&mut self, ui: &Ui, on: &eframe::egui::Response, d: &View) {
        context(ui, on, |ui| {
            match d.state {
                State::Running | State::Queued => if item(ui, Icon::Pause, "Pause").clicked() { self.pause(d.id) },
                State::Paused => if item(ui, Icon::Play, "Resume").clicked() { self.resume(d.id) },
                State::Failed => if item(ui, Icon::RotateCw, "Try again").clicked() { self.resume(d.id) },
                State::Done => if let Some(path) = &d.path {
                    if item(ui, Icon::FolderOpen, "Show in folder").clicked() {
                        self.settle(opener::reveal(path).map_err(text));
                    }
                    if archiver::is_archive(path) {
                        if item(ui, Icon::ArchiveRestore, "Extract").clicked() {
                            self.unpack(path.clone());
                        }
                        if item(ui, Icon::Archive, "Look inside").clicked() {
                            self.page = Page::Archiver;
                            self.load(path.clone(), None);
                        }
                    }
                },
            }
            if item(ui, Icon::Layers, if self.open.is_some_and(|o| o.0 == d.id) { "Close details" } else { "Details" }).clicked() {
                self.inspect(d.id);
            }
            divider(ui);
            if item(ui, Icon::Link, "Copy link").clicked() {
                ui.ctx().copy_text(d.url.clone());
            }
            if let Some(path) = &d.path && item(ui, Icon::Copy, "Copy file path").clicked() {
                ui.ctx().copy_text(path.display().to_string());
            }
            divider(ui);
            let gone = if d.state == State::Done { item(ui, Icon::X, "Clear from the list") } else { danger(ui, Icon::Trash2, "Delete") };
            if gone.clicked() {
                self.remove(d.id);
            }
        });
    }

    fn remove(&self, id: i64) {
        let app = self.app.clone();
        self.attempt(async move { app.engine.remove(id).await.map_err(text) }, |_, _| {});
    }

    fn inspector(&mut self, ui: &mut Ui, rect: Rect, d: &View) {
        ui.painter().rect_filled(rect, 0.0, SURFACE);
        ui.painter().vline(rect.left() + 0.5, rect.y_range(), Stroke::new(1.0, SUBTLE));
        let (top, rest) = rect.split_top_bottom_at_y(rect.top() + 45.0);
        let tools = area(ui, Rect::from_min_max(top.min, top.max - vec2(8.0, 0.0)), "details tools", from_right(), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if icon_button(ui, Icon::X, "Close details", false) {
                self.open = None;
            }
            self.download_buttons(ui, d);
            ui.min_rect().width()
        });
        let name = Rect::from_min_max(top.min + vec2(16.0, 0.0), top.max - vec2(tools + 16.0, 0.0));
        head(&d.name).paint(ui, name, Align::Min);
        ui.interact(name, Id::unique("details name"), Sense::hover()).on_hover_text(&d.name);
        hline(ui, rect.x_range(), rest.top() - 1.0);
        area(ui, rest, ("details", d.id), down(), |ui| {
            ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                eframe::egui::Frame::new().inner_margin(16).show(ui, |ui| self.details(ui, d));
            });
        });
    }

    fn details(&mut self, ui: &mut Ui, d: &View) {
        let wide = ui.available_width();
        let title = |ui: &mut Ui, name: &str, value: String| {
            let (r, _) = ui.allocate_exact_size(vec2(wide, 20.0), Sense::hover());
            head(name).paint(ui, r, Align::Min);
            num(value).dim().paint(ui, r, Align::Max);
            ui.add_space(8.0);
        };
        let nothing = Default::default();
        let samples = self.samples.get(&d.id).unwrap_or(&nothing);
        let high = samples.iter().map(|s| s.values().sum::<u64>()).max().unwrap_or(0).max(8_000_000);
        title(ui, "Speed", format!("top {}", speed(high)));
        let (chart, _) = ui.allocate_exact_size(vec2(wide, 96.0), Sense::hover());
        stacked_area(ui, chart, samples, high, |id| self.color(id));
        ui.add_space(8.0);
        let mut loaded: BTreeMap<&String, u64> = BTreeMap::new();
        for c in d.chunks.iter().filter(|c| c.done > 0) {
            if let Some(id) = &c.adapter {
                *loaded.entry(id).or_default() += c.done;
            }
        }
        for (id, bytes) in loaded {
            let (r, _) = ui.allocate_exact_size(vec2(wide, 24.0), Sense::hover());
            dot(ui, pos2(r.left() + 4.0, r.center().y), self.color(Some(id)));
            let name = self.adapters.iter().find(|a| a.adapter.id == *id).map_or("Disconnected", |a| label(a));
            t(name).paint(ui, Rect::from_min_max(r.min + vec2(16.0, 0.0), r.max - vec2(170.0, 0.0)), Align::Min);
            num(size(bytes)).dim().paint(ui, Rect::from_min_max(r.min, r.max - vec2(88.0, 0.0)), Align::Max);
            num(speed(d.speeds.get(id).copied().unwrap_or(0))).paint(ui, r, Align::Max);
        }
        ui.add_space(20.0);
        let racing = d.chunks.iter().filter(|c| c.busy > 1).count();
        title(ui, "Parts", if racing > 0 { format!("{racing} raced") } else { d.chunks.len().to_string() });
        let rows = d.chunks.len().div_ceil(map_columns(d.chunks.len())).max(1);
        let (map, _) = ui.allocate_exact_size(vec2(wide, rows as f32 * 12.0), Sense::hover());
        chunk_map(ui, map, &d.chunks, |id| self.color(id));
        ui.add_space(20.0);
        let id = d.id;
        if d.state != State::Done {
            head("Speed cap").show(ui);
            ui.add_space(4.0);
            if let Some(cap) = cap_slider(ui, d.options.cap, &format!("Speed cap for {}", d.name)) {
                let app = self.app.clone();
                // The engine answers with the next list, so the slider shouldn't jump back until then.
                Arc::make_mut(&mut self.downloads).iter_mut().filter(|v| v.id == id).for_each(|v| v.options.cap = cap);
                self.attempt(async move { app.engine.set_cap(id, cap).await.map_err(text) }, |_, _| {});
            }
            ui.add_space(20.0);
        }
        if d.state != State::Done && archiver::is_archive(Path::new(&d.name)) {
            let on = d.options.extract.unwrap_or(self.prefs.auto_extract);
            split(ui, 28.0, 0.0, |ui| {
                head("Auto-Extract").show(ui);
                t("Unpacks it into a folder when it is complete.").dim().wrap(ui);
            }, |ui| {
                if switch(ui, on, &format!("Unpack {} when it is complete", d.name)) {
                    let app = self.app.clone();
                    self.attempt(async move { app.engine.set_extract(id, Some(!on)).await.map_err(text) }, |_, _| {});
                }
            });
            ui.add_space(20.0);
        }
        let mut facts = vec![("Link", d.url.clone()), ("Saved as", d.path.as_ref().map_or("not yet known".into(), |p| p.display().to_string()))];
        if let Some(q) = d.options.quality {
            facts.push(("Quality", quality(q)));
        } else if let Some(s) = &d.server {
            facts.push(("Ranges", if s.ranges { "supported, so every connection can help" } else { "not supported, so one connection loads it" }.into()));
            facts.push(("ETag", s.etag.clone().unwrap_or("none".into())));
            facts.push(("Modified", s.modified.clone().unwrap_or("not given".into())));
        }
        facts.push(("Checksum", match &d.options.checksum {
            None => "none given".into(),
            Some(_) if d.state == State::Done => "matches".into(),
            Some(_) if d.stage == Some("checking") => "checking".into(),
            Some(c) => format!("{}, checked at the end", if c.len() == 64 { "SHA-256" } else { "MD5" }),
        }));
        for (name, value) in facts {
            t(name).size(12.0).dim().show(ui);
            num(value).select(ui);
            ui.add_space(8.0);
        }
    }

    /// What the archiver does now, in one line.
    pub fn task_line(&mut self, ui: &mut Ui, rect: Rect, task: &TaskView, name: bool) {
        let r = ui.interact(rect, Id::unique(("task", task.id, name)), Sense::click());
        let stop = task.stage == Stage::Running;
        if name {
            context(ui, &r, |ui| {
                if task.made && item(ui, Icon::FolderOpen, "Show in folder").clicked() {
                    let shown = self.app.archives.reveal(task.id);
                    self.settle(shown);
                }
                if task.stage == Stage::Failed && item(ui, Icon::RotateCw, "Try again").clicked() {
                    self.app.archives.again(task.id, None);
                }
                if item(ui, Icon::X, if stop { "Stop" } else { "Dismiss" }).clicked() {
                    self.app.archives.dismiss(task.id);
                }
            });
        }
        let (words, tone) = match task.stage {
            Stage::Running => (format!("{} {}%", match task.kind { "extract" => "Unpacking", "test" => "Testing", _ => "Packing" }, task.percent), MAIN),
            Stage::Waiting => ("Waiting for the archive before it".into(), DIM),
            Stage::Done => (task.note.clone(), OK),
            Stage::Failed => (task.note.clone(), BAD),
            Stage::Locked => (task.note.clone(), WARN),
        };
        let tools = area(ui, rect, ("task tools", task.id, name), from_right(), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if icon_button(ui, Icon::X, &if stop { format!("Stop {}", task.name) } else { "Dismiss".into() }, false) {
                self.app.archives.dismiss(task.id);
            }
            if task.made && icon_button(ui, Icon::FolderOpen, "Show in its folder", false) {
                let shown = self.app.archives.reveal(task.id);
                self.settle(shown);
            }
            ui.min_rect().width()
        });
        area(ui, Rect::from_min_max(rect.min, rect.max - vec2(tools + 12.0, 0.0)), ("task text", task.id, name), row(), |ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            if name {
                let title = t(&task.name).medium();
                let (r, hover) = ui.allocate_exact_size(vec2(title.width(ui).min(240.0), 28.0), Sense::hover());
                title.paint(ui, r, Align::Min);
                hover.on_hover_text(task.archive.as_ref().map_or(task.name.clone(), |p| p.display().to_string()));
            }
            let extra = match task.stage { Stage::Running => 172.0, Stage::Locked => 250.0, _ => 0.0 };
            let words = t(words).color(tone);
            let (r, hover) = ui.allocate_exact_size(vec2(words.width(ui).min(ui.available_width() - extra).max(0.0), 28.0), Sense::hover());
            words.paint(ui, r, Align::Min);
            if !task.note.is_empty() {
                hover.on_hover_text(&task.note);
            }
            if stop {
                let (r, _) = ui.allocate_exact_size(vec2(160.0, 4.0), Sense::hover());
                ui.painter().rect_filled(r, 0.0, ELEVATED);
                ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(160.0 * task.percent as f32 / 100.0, 4.0)), 0.0, MAIN);
            }
            if task.stage == Stage::Locked && let Some(p) = self.password(ui, Id::unique(("unlock", task.id, name)), &format!("Password of {}", task.name), 144.0, 28.0) {
                self.app.archives.again(task.id, Some(p));
            }
        });
    }
}
