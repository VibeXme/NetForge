//! One card with everything about each connection.

use dl_engine::{Budget, Period};
use eframe::egui::{Align, Frame, Id, Rect, ScrollArea, Sense, Stroke, StrokeKind, Ui, WidgetInfo, Role, pos2, vec2};
use multi_nic::Kind;

use crate::AdapterView;
use crate::charts::sparkline;
use crate::format::{color, label, link, ping, size, speed};
use crate::gui::Gui;
use crate::kit::*;

pub const COLORS: [&str; 7] = ["#f59e0b", "#38bdf8", "#34d399", "#fb7185", "#a3e635", "#f97316", "#e5e7eb"];
const PERIODS: [(Period, &str, &str); 3] = [(Period::Day, "a day", "today"), (Period::Week, "a week", "this week"), (Period::Month, "a month", "this month")];

pub fn kind_name(kind: Kind, other: &'static str) -> &'static str {
    match kind {
        Kind::Ethernet => "Ethernet",
        Kind::Wifi => "Wi-Fi",
        Kind::Virtual => "Virtual",
        Kind::Other => other,
    }
}

/// Bytes from a number of gigabytes, written with a point or a comma. Zero for nothing.
fn bytes(text: &str) -> Option<u64> {
    if text.trim().is_empty() {
        return Some(0);
    }
    text.trim().replace(',', ".").parse::<f64>().ok().filter(|g| g.is_finite() && *g > 0.0).map(|g| (g * 1e9).round() as u64)
}

impl Gui {
    pub fn networks_page(&mut self, ui: &mut Ui) {
        ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            Frame::new().inner_margin(16).show(ui, |ui| {
                let list = self.adapters.clone();
                if list.is_empty() {
                    t("No connection found. Plug in a cable or join a Wi-Fi network.").dim().show(ui);
                }
                let (n, w) = columns(ui.available_width(), 360.0, 12.0);
                for (i, line) in list.chunks(n).enumerate() {
                    let top = ui.cursor().min;
                    let mut high = 0.0_f32;
                    for (k, a) in line.iter().enumerate() {
                        let at = pos2(top.x + k as f32 * (w + 12.0), top.y);
                        high = high.max(fit_card(ui, ("network", i, k), at, w, |ui| self.network(ui, a)).height());
                    }
                    ui.allocate_exact_size(vec2(ui.available_width(), high + 12.0), Sense::hover());
                }
            });
        });
    }

    fn network(&mut self, ui: &mut Ui, a: &AdapterView) {
        let id = a.adapter.id.as_str();
        let (top, r) = ui.allocate_exact_size(vec2(ui.available_width(), 53.0), Sense::click());
        self.adapter_menu(ui, &r, a);
        dot(ui, pos2(top.left() + 20.0, top.center().y), color(&a.prefs.color));
        let at = Rect::from_min_max(top.min + vec2(32.0, 12.0), top.max - vec2(56.0, 12.0));
        let named = area(ui, at, "name", down(), |ui| {
            let about = format!("Nickname for {}", a.adapter.name);
            self.edit(ui, Id::unique(("nickname", id)), &a.prefs.nickname, Field { hint: &a.adapter.name, label: &about, limit: 40, bare: true, weight: 600.0, ..Default::default() }, vec2(at.width(), 28.0))
        });
        if let Some((name, true)) = named {
            self.save_adapter(id, |p| p.nickname = name.trim().into());
        }
        if area(ui, Rect::from_min_max(top.min, top.max - vec2(16.0, 0.0)), "on", from_right(), |ui| switch(ui, a.prefs.enabled, &format!("Use {} for downloads", label(a)))) {
            self.save_adapter(id, |p| p.enabled = !p.enabled);
        }
        hline(ui, top.x_range(), top.bottom() - 1.0);
        Frame::new().inner_margin(16).show(ui, |ui| {
            let wide = ui.available_width();
            let (chart, _) = ui.allocate_exact_size(vec2(wide, 20.0), Sense::hover());
            sparkline(ui, chart, self.received.get(id), None, color(&a.prefs.color));
            ui.add_space(16.0);
            let all = |list: Vec<String>| if list.is_empty() { "none".into() } else { list.join(", ") };
            let facts = [
                ("Type", kind_name(a.adapter.kind, "Other").to_owned()), ("Link speed", link(a.adapter.link_bps)),
                ("IPv4", all(a.adapter.ipv4.iter().map(ToString::to_string).collect())), ("IPv6", all(a.adapter.ipv6.iter().take(1).map(ToString::to_string).collect())),
                ("Gateway", all(a.adapter.gateway.iter().map(ToString::to_string).collect())), ("Ping", ping(a.health.rtt_ms)), ("Download", speed(a.rx_bps)), ("Upload", speed(a.tx_bps)),
            ];
            for pair in facts.chunks(2) {
                let (line, _) = ui.allocate_exact_size(vec2(wide, 48.0), Sense::hover());
                for (k, (name, value)) in pair.iter().enumerate() {
                    let half = (wide - 16.0) / 2.0;
                    let at = Rect::from_min_size(line.min + vec2(k as f32 * (half + 16.0), 0.0), vec2(half, 40.0));
                    area(ui, at, *name, down(), |ui| {
                        t(*name).size(12.0).dim().show(ui);
                        let r = num(value).show(ui);
                        context(ui, &r, |ui| {
                            if item(ui, Icon::Copy, "Copy").clicked() {
                                ui.ctx().copy_text(value.clone());
                            }
                        });
                    });
                }
            }
            ui.add_space(8.0);
            t("Colour").size(12.0).dim().show(ui);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                for c in COLORS {
                    let (rect, r) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                    let on = a.prefs.color == c;
                    r.widget_info(|| WidgetInfo::selected(Role::Button, true, on, format!("Colour {c}")));
                    ui.painter().rect(rect, 4.0, color(c), Stroke::new(if on { 1.5 } else { 0.0 }, eframe::egui::Color32::WHITE), StrokeKind::Inside);
                    if r.clicked() {
                        self.save_adapter(id, |p| p.color = c.into());
                    }
                }
                let now = color(&a.prefs.color);
                let mut rgb = [now.r(), now.g(), now.b()];
                if ui.color_edit_button_srgb(&mut rgb).on_hover_text("Another colour").changed() {
                    self.save_adapter(id, |p| p.color = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]));
                }
            });
            ui.add_space(16.0);
            t("Speed cap for downloads").size(12.0).dim().show(ui);
            if let Some(cap) = cap_slider(ui, a.prefs.cap, &format!("Speed cap for {}", label(a))) {
                self.save_adapter(id, |p| p.cap = cap);
            }
            ui.add_space(16.0);
            self.budget(ui, a);
        });
    }

    fn budget(&mut self, ui: &mut Ui, a: &AdapterView) {
        let (id, b) = (a.adapter.id.as_str(), a.prefs.budget.as_ref());
        let wide = ui.available_width();
        t("Data budget for downloads").size(12.0).dim().show(ui);
        ui.add_space(6.0);
        let (line, _) = ui.allocate_exact_size(vec2(wide, 32.0), Sense::hover());
        area(ui, line, "budget", row(), |ui| {
            let now = b.map(|b| (b.bytes as f64 / 1e9).to_string()).unwrap_or_default();
            let typed = self.edit(ui, Id::unique(("budget", id)), &now, Field { hint: "None", label: "Budget in GB", mono: true, limit: 12, ..Default::default() }, vec2(80.0, 32.0));
            if let Some(bytes) = typed.and_then(|(t, _)| bytes(&t)) {
                let old = b.cloned().unwrap_or(Budget { period: Period::Month, bytes: 0, stop: true });
                self.save_adapter(id, |p| p.budget = (bytes > 0).then_some(Budget { bytes, ..old }));
            }
            t("GB").show(ui);
            let at = PERIODS.iter().find(|p| p.0 == b.map_or(Period::Month, |b| b.period)).unwrap();
            if let Some(i) = select(ui, vec2(92.0, 32.0), Look::Field, at.1, "Budget period", b.is_some(), &PERIODS.map(|p| p.1.to_owned())) {
                self.save_adapter(id, |p| p.budget.iter_mut().for_each(|b| b.period = PERIODS[i].0));
            }
        });
        if let Some(b) = b {
            let stop = area(ui, line, "stop", from_right(), |ui| {
                let flip = switch(ui, b.stop, "Stop at limit");
                t("Stop at limit").show(ui);
                flip
            });
            if stop {
                self.save_adapter(id, |p| p.budget.iter_mut().for_each(|b| b.stop = !b.stop));
            }
            let part = (a.used as f32 / b.bytes.max(1) as f32).min(1.0);
            ui.add_space(8.0);
            let (bar, _) = ui.allocate_exact_size(vec2(wide, 4.0), Sense::hover());
            ui.painter().rect_filled(bar, 0.0, ELEVATED);
            ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(wide * part, 4.0)), 0.0, if part >= 1.0 { BAD } else if part >= 0.8 { WARN } else { MAIN });
        }
        ui.add_space(6.0);
        let when = PERIODS.iter().find(|p| p.0 == b.map_or(Period::Month, |b| b.period)).unwrap().2;
        let (r, _) = ui.allocate_exact_size(vec2(wide, 20.0), Sense::hover());
        num(format!("{} {}{when}", size(a.used), b.map_or(String::new(), |b| format!("of {} ", size(b.bytes))))).dim().paint(ui, r, Align::Min);
    }
}

#[cfg(test)]
mod tests {
    use super::bytes;

    #[test]
    fn reads_a_budget() {
        assert_eq!([bytes("1,5"), bytes(" 2 "), bytes(""), bytes("x"), bytes("-1")], [Some(1_500_000_000), Some(2_000_000_000), Some(0), None, None]);
    }
}
