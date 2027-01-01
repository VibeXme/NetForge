//! Which connection each program uses.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use eframe::egui::{Align, Color32, ColorImage, Frame, Id, Key, Rect, Response, ScrollArea, Sense, TextureOptions, Ui, WidgetInfo, Role, pos2, vec2};
use net_router::probe::{Fate, Probe};
use net_router::rules::{Config, DEFAULT, Group, PRIORITY, Profile, Rule, Setup, State, Tier};

use crate::charts::sparkline;
use crate::format::{color, is_program, label, ping, program_name, speed};
use crate::gui::Gui;
use crate::kit::*;
use crate::networks::kind_name;
use crate::routing::{self, Routing, RuleView, Seen};
use crate::{AdapterView, text};

#[derive(Default)]
pub struct RoutingView {
    /// Windows asks for permission, or the service starts.
    busy: bool,
    probing: bool,
    probed: Option<(String, Probe)>,
    /// The name of a profile that is being saved.
    naming: Option<String>,
    tab: usize,
    query: String,
    open: Option<String>,
}

fn on_priority(s: &Setup, r: &Rule) -> bool {
    s.groups.iter().find(|g| Some(&g.name) == r.group.as_ref()).map_or(r.adapter.as_str(), |g| &g.adapter) == PRIORITY
}

/// Ready-made behaviour for the programs that are already pinned.
type Ready = (&'static str, &'static str, fn(Setup) -> Setup);
const READY: [Ready; 3] = [
    ("Gaming Isolation", "Programs on the priority connection have it for themselves: downloads leave it, and nothing falls back", |s| with(s, |r| (r.strict, r.game) = (true, true))),
    ("Balanced", "Programs on the priority connection share it with downloads, and fall back when it is gone", |s| with(s, |r| (r.strict, r.game) = (false, false))),
    ("Stream + Play", "Games stay on the priority connection. Programs in the group Stream use the default one, marked like a game", |mut s| {
        s.groups.retain(|g| g.name != "Stream");
        s.groups.push(Group { name: "Stream".into(), adapter: DEFAULT.into(), tier: Some(Tier::Game) });
        with(s, |r| (r.strict, r.game) = (false, true))
    }),
];

fn with(mut s: Setup, change: fn(&mut Rule)) -> Setup {
    let old = s.clone();
    s.rules.iter_mut().filter(|r| on_priority(&old, r)).for_each(change);
    s
}

const TIERS: [(Tier, &str, &str); 4] = [(Tier::Voice, "EF", "Real-Time / Voice"), (Tier::Game, "CS4", "Gaming / Interactive"), (Tier::Normal, "STD", "Normal"), (Tier::Bulk, "BG", "Background / Bulk")];

fn tier_of(t: Tier) -> (Tier, &'static str, &'static str) {
    *TIERS.iter().find(|x| x.0 == t).unwrap()
}

/// One line, for people who don't know what a mark is either.
fn verdict(p: &Probe) -> String {
    let word = |f| match f { Fate::Preserved => "Preserved", Fate::Stripped => "Stripped", Fate::Unknown => "Unknown" };
    let wan = match p.lost_at {
        Some(n) if p.wan == Fate::Stripped => format!("Stripped after {} {}", n.saturating_sub(1), if n == 2 { "router" } else { "routers" }),
        _ => word(p.wan).into(),
    };
    format!("LAN: {} · WAN: {wan} · {}", word(p.lan), if p.drops { "Drops marked packets" } else if p.slow { "Slows marked packets" } else { "No drops" })
}

struct Line<'a> {
    path: &'a str,
    rule: Option<&'a RuleView>,
    live: Vec<&'a Seen>,
}

impl Line<'_> {
    fn total(&self, f: fn(&Seen) -> u64) -> u64 {
        self.live.iter().map(|p| f(p)).sum()
    }
}

/// Rules first, then everything that runs. A program that a rule covers isn't listed twice.
fn lines<'a>(rules: &'a [RuleView], programs: &'a [Seen]) -> Vec<Line<'a>> {
    let by_path: HashMap<String, &Seen> = programs.iter().map(|p| (p.path.to_lowercase(), p)).collect();
    let mut covered = HashSet::new();
    let mut all: Vec<Line> = rules.iter().map(|r| {
        let keys: Vec<String> = r.status.programs.iter().map(|p| p.to_lowercase()).collect();
        let live = keys.iter().filter_map(|k| by_path.get(k).copied()).collect();
        covered.extend(keys);
        Line { path: &r.status.rule.exe, rule: Some(r), live }
    }).collect();
    all.extend(programs.iter().filter(|p| !covered.contains(&p.path.to_lowercase())).map(|p| Line { path: &p.path, rule: None, live: vec![p] }));
    all
}

const TABS: [&str; 5] = ["All", "Pinned / Custom", "Priority Group", "Default Route", "Running Now"];

fn in_tab(l: &Line, tab: usize, s: &Setup) -> bool {
    let target = l.rule.and_then(|r| r.status.target.as_ref());
    match tab {
        1 => l.rule.is_some(),
        2 => s.priority.is_some() && target == s.priority.as_ref(),
        3 => l.rule.is_none() || target == s.default.as_ref(),
        4 => !l.live.is_empty() || l.rule.is_some_and(|r| r.running),
        _ => true,
    }
}

/// Moves a program into a group. A new group starts with the connection of its first program.
fn join(s: &mut Setup, exe: &str, group: &str) {
    let at = s.rules.iter().position(|r| r.exe.eq_ignore_ascii_case(exe)).unwrap_or_else(|| {
        s.rules.push(Rule { exe: exe.into(), adapter: DEFAULT.into(), ..Default::default() });
        s.rules.len() - 1
    });
    let rule = &mut s.rules[at];
    rule.group = Some(group.to_owned()).filter(|g| !g.is_empty());
    if !group.is_empty() && !s.groups.iter().any(|g| g.name == group) {
        s.groups.push(Group { name: group.into(), adapter: rule.adapter.clone(), tier: None });
    }
}

/// The widths of the columns after the program's name.
const COLUMNS: [(&str, f32, Align); 8] = [
    ("Connection", 180.0, Align::Min), ("Group", 92.0, Align::Min), ("QoS", 68.0, Align::Min), ("Down", 80.0, Align::Max), ("Up", 80.0, Align::Max), ("Sockets", 50.0, Align::Max), ("If offline", 64.0, Align::Min), ("", 56.0, Align::Max),
];
const GAP: f32 = 12.0;

impl Gui {
    pub fn routing_page(&mut self, ui: &mut Ui) {
        let Some(r) = self.routing.clone() else { return };
        ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            Frame::new().inner_margin(16).show(ui, |ui| {
                self.routing_head(ui, &r);
                self.routed_adapters(ui, &r);
                if r.service != "on" {
                    return;
                }
                self.profiles(ui, &r.config);
                self.qos(ui, &r);
                self.groups(ui, &r.config);
                self.programs(ui, &r);
                ui.add_space(16.0);
                ui.scope(|ui| {
                    ui.set_max_width(ui.available_width().min(640.0));
                    rule(ui);
                    split(ui, 28.0, 12.0, |ui| {
                        t("Keep rules while NetForge is closed").medium().show(ui);
                        t("Otherwise closing NetForge brings back Windows' normal routing at once.").dim().wrap(ui);
                    }, |ui| {
                        if switch(ui, r.config.background, "Keep rules while NetForge is closed") {
                            self.save_routing(|c| c.background = !c.background);
                        }
                    });
                    t("Windows looks up names for all programs itself, so those lookups use the default connection and don't follow a program's rule.").dim().wrap(ui);
                });
            });
        });
    }

    fn change_service(&mut self, install: bool) {
        self.view.busy = true;
        self.later(async move { if install { routing::install().await } else { routing::uninstall().await } }, |g, answer| {
            g.view.busy = false;
            match answer {
                Ok(r) => {
                    g.problem.clear();
                    g.routing = Some(Arc::new(r));
                }
                Err(e) => g.problem = e,
            }
        });
    }

    fn routing_head(&mut self, ui: &mut Ui, r: &Routing) {
        let (title, about, action) = match r.service {
            "on" => ("App Routing", "Applies to new connections, so restart a program that is already open.", ""),
            "old" => ("The routing service needs an update", "It is from another version of NetForge. Your rules stay. Windows asks for administrator rights once.", "Update"),
            "stopped" => ("The routing service isn't running", r.problem.as_deref().unwrap_or("Start it again, or remove it if you don't need it."), "Start again"),
            _ => ("App Routing is off", "It gives each program the connection you choose. Windows asks for administrator rights once, and a small service then starts with Windows. It adds no driver.", "Turn on"),
        };
        split(ui, 210.0, 0.0, |ui| {
            ui.set_max_width(ui.available_width().min(640.0));
            ui.horizontal(|ui| {
                add_dot(ui, if r.active { OK } else { IDLE });
                head(title).show(ui);
            });
            t(about).dim().wrap(ui);
            if let Some(p) = r.problem.as_ref().filter(|_| r.service == "on") {
                t(p).color(BAD).select(ui);
            }
        }, |ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            if r.service != "off" && button("Remove").enabled(!self.view.busy).show(ui) {
                self.change_service(false);
            }
            if r.service == "on" {
                if switch(ui, r.config.on, "App Routing") {
                    self.save_routing(|c| c.on = !c.on);
                }
            } else if button(action).enabled(!self.view.busy).show(ui) {
                self.change_service(true);
            }
        });
        ui.add_space(12.0);
    }

    fn routed_adapters(&mut self, ui: &mut Ui, r: &Routing) {
        rule(ui);
        ui.add_space(12.0);
        let (list, c, ready) = (self.adapters.clone(), &r.config, r.service == "on");
        let (n, w) = columns(ui.available_width(), 290.0, 8.0);
        let high = if c.qos { 192.0 } else { 170.0 };
        let rows = list.len().div_ceil(n) as f32;
        let (all, _) = ui.allocate_exact_size(vec2(ui.available_width(), rows * (high + 8.0)), Sense::hover());
        for (i, a) in list.iter().enumerate() {
            let at = all.min + vec2((i % n) as f32 * (w + 8.0), (i / n) as f32 * (high + 8.0));
            let used = r.rules.iter().any(|x| x.running && x.status.target.as_ref() == Some(&a.adapter.id) && x.status.state == State::Active);
            self.routed_adapter(ui, Rect::from_min_size(at, vec2(w, high)), a, c, ready, used);
        }
        let s = &c.setup;
        if ready && s.default.is_some() && s.priority.is_some() && s.default != s.priority && quiet(ui, Some(Icon::ArrowLeftRight), "Swap default and priority").clicked() {
            self.save_routing(|c| std::mem::swap(&mut c.setup.default, &mut c.setup.priority));
        }
        ui.add_space(12.0);
    }

    fn routed_adapter(&mut self, ui: &mut Ui, rect: Rect, a: &AdapterView, c: &Config, ready: bool, used: bool) {
        card(ui, rect);
        let r = ui.interact(rect, Id::unique(("routed", &a.adapter.id)), Sense::click());
        self.adapter_menu(ui, &r, a);
        area(ui, rect.shrink2(vec2(12.0, 8.0)), ("routed card", &a.adapter.id), down(), |ui| {
            let wide = ui.available_width();
            let line = |ui: &mut Ui, h: f32| ui.allocate_exact_size(vec2(wide, h), Sense::hover()).0;
            let top = line(ui, 20.0);
            dot(ui, pos2(top.left() + 4.0, top.center().y), if a.adapter.is_online() { color(&a.prefs.color) } else { IDLE });
            let name = head(label(a)).paint(ui, Rect::from_min_max(top.min + vec2(16.0, 0.0), top.max - vec2(150.0, 0.0)), Align::Min);
            t(kind_name(a.adapter.kind, "USB or other")).size(12.0).dim().paint(ui, Rect::from_min_max(pos2(name.right() + 8.0, top.top()), top.max), Align::Min);
            if a.best {
                let words = t("Best for games").size(12.0).color(OK).paint(ui, top, Align::Max);
                ui.interact(words, ui.scope_id().with("best"), Sense::hover()).on_hover_text("Lowest ping, steadiest and without lost packets right now");
            }
            ui.add_space(4.0);
            let from = a.adapter.ipv4.first().map_or("no address".into(), ToString::to_string);
            let at = line(ui, 20.0);
            num(format!("{from} via {}", a.adapter.gateway.map_or("no router".into(), |g| g.to_string()))).dim().paint(ui, at, Align::Min);
            ui.add_space(4.0);
            let at = line(ui, 20.0);
            let mut x = at.left();
            let jitter = a.health.jitter_ms.map_or("–".into(), |j| format!("{j:.1} ms"));
            for (name, value, tone) in [("Ping", ping(a.health.rtt_ms), MAIN), ("Jitter", jitter, MAIN), ("Loss", format!("{:.0}%", a.health.loss), if a.health.loss > 0.0 { WARN } else { MAIN })] {
                x = num(name).dim().paint(ui, Rect::from_min_max(pos2(x, at.top()), at.max), Align::Min).right() + 6.0;
                x = num(value).color(tone).paint(ui, Rect::from_min_max(pos2(x, at.top()), at.max), Align::Min).right() + 16.0;
            }
            ui.add_space(6.0);
            let chart = line(ui, 20.0);
            sparkline(ui, chart, self.received.get(&a.adapter.id), self.sent.get(&a.adapter.id), color(&a.prefs.color));
            ui.add_space(4.0);
            let at = line(ui, 20.0);
            num(format!("↓ {}", speed(a.rx_bps))).paint(ui, at, Align::Min);
            num(format!("↑ {}", speed(a.tx_bps))).dim().paint(ui, at, Align::Max);
            if c.qos {
                ui.add_space(2.0);
                let at = line(ui, 20.0);
                num(format!("Hi-Prio TX {}", speed(a.high_tx))).size(11.0).dim().paint(ui, at, Align::Min);
                num(if a.paced { "Downloads make room".into() } else { format!("Bulk TX {}", speed(a.bulk_tx)) }).size(11.0).dim().paint(ui, at, Align::Max);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let id = Some(a.adapter.id.clone());
                for (name, on, about, priority) in [
                    ("DEFAULT", c.setup.default == id, "Use this connection for everything without a rule", false),
                    ("PRIORITY", c.setup.priority == id, "Use this connection for games, calls and everything you pin", true),
                ] {
                    let fade = if ready { 1.0 } else { 0.4 };
                    let (tone, border, fill) = if on { (CANVAS, MAIN, MAIN) } else { (DIM, SUBTLE, Color32::TRANSPARENT) };
                    let r = pill(ui, name, tone.gamma_multiply(fade), border.gamma_multiply(fade), fill.gamma_multiply(fade), if ready { Sense::click() } else { Sense::hover() });
                    r.widget_info(|| WidgetInfo::selected(Role::Button, ready, on, format!("{name} for {}", label(a))));
                    if r.on_hover_text(if on { format!("Takes the role away from {}", label(a)) } else { about.into() }).clicked() {
                        let new = id.clone().filter(|_| !on);
                        self.save_routing(|c| if priority { c.setup.priority = new } else { c.setup.default = new });
                    }
                }
                if used {
                    pill(ui, "ACTIVE", OK, OK.gamma_multiply(0.4), Color32::TRANSPARENT, Sense::hover()).on_hover_text("A running program uses it through a rule");
                }
            });
        });
    }

    fn profiles(&mut self, ui: &mut Ui, c: &Config) {
        rule(ui);
        ui.add_space(12.0);
        flow(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            head("Profiles").show(ui);
            ui.add_space(4.0);
            let now = &c.setup;
            for (name, about, make) in READY {
                let on = now.rules.iter().any(|r| on_priority(now, r)) && make(now.clone()) == *now;
                if chip(ui, name, on, None, false).on_hover_text(about).clicked() {
                    self.save_routing(|c| c.setup = make(c.setup.clone()));
                }
            }
            for p in &c.profiles {
                let r = chip(ui, &p.name, p.setup == *now, None, false);
                context(ui, &r, |ui| {
                    if item(ui, Icon::Play, "Use").clicked() {
                        self.save_routing(|c| c.setup = p.setup.clone());
                    }
                    if item(ui, Icon::Save, "Replace with the current setup").clicked() {
                        self.save_profile(p.name.clone());
                    }
                    if danger(ui, Icon::Trash2, "Delete the profile").clicked() {
                        self.save_routing(|c| c.profiles.retain(|x| x.name != p.name));
                    }
                });
                if r.on_hover_text("Brings back the connections, groups and rules you saved. Right-click to delete it").clicked() {
                    self.save_routing(|c| c.setup = p.setup.clone());
                }
            }
            match self.view.naming.take() {
                None => if quiet(ui, Some(Icon::Save), "Save current").clicked() {
                    self.view.naming = Some(String::new());
                    ui.memory_mut(|m| m.request_focus(Id::unique("profile")));
                },
                Some(mut name) => {
                    let r = Field { hint: "Profile name", label: "Profile name", limit: 30, ..Default::default() }.show(ui, Id::unique("profile"), &mut name, vec2(144.0, 28.0));
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if button("Save").height(28.0).show(ui) || enter {
                        self.save_profile(name.trim().into());
                    } else if !ui.input(|i| i.key_pressed(Key::Escape)) {
                        self.view.naming = Some(name);
                    }
                }
            }
        });
        ui.add_space(12.0);
    }

    fn save_profile(&mut self, name: String) {
        if !name.is_empty() {
            self.save_routing(|c| {
                c.profiles.retain(|p| p.name != name);
                c.profiles.push(Profile { name, setup: c.setup.clone() });
            });
        }
    }

    fn qos(&mut self, ui: &mut Ui, r: &Routing) {
        rule(ui);
        let c = &r.config;
        let over = self.adapters.iter().filter(|a| a.adapter.is_online()).max_by_key(|a| Some(&a.adapter.id) == c.setup.priority.as_ref()).map(|a| (a.adapter.id.clone(), label(a).to_owned()));
        let probed = self.view.probed.take();
        let bad = probed.as_ref().is_some_and(|(_, p)| p.drops || p.slow);
        let mut local = false;
        split(ui, if c.qos { 366.0 } else { 180.0 }, 12.0, |ui| {
            ui.set_max_width(ui.available_width().min(640.0));
            ui.horizontal(|ui| {
                head("Quality of Service").show(ui);
                let on = c.qos && r.active;
                let badge = if !on { "OFF" } else if c.unmarked { "LOCAL ONLY" } else { "DSCP + LOCAL QUEUE" };
                pill(ui, badge, if on { OK } else { DIM }, if on { OK.gamma_multiply(0.4) } else { SUBTLE }, Color32::TRANSPARENT, Sense::hover());
            });
            t("Hints to your router and Wi-Fi queue that priority apps' packets should be transmitted first. Some routers or ISPs may misbehave or throttle marked packets. While a game or call runs, NetForge's downloads also slow down as soon as the ping rises.").dim().wrap(ui);
            if let Some((name, p)) = &probed {
                ui.add_space(6.0);
                num(format!("{name}: {}", verdict(p))).color(if bad { WARN } else { MAIN }).wrap(ui).on_hover_text(format!("Answers without and with a mark: {} and {} of {}", p.plain.0, p.marked.0, p.sent));
            }
            if bad && !c.unmarked {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    t("Marks hurt on this connection.").color(WARN).show(ui);
                    local = button("Use local queue only").show(ui);
                });
            }
        }, |ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            if switch(ui, c.qos, "Quality of Service") {
                self.save_routing(|c| c.qos = !c.qos);
            }
            if c.qos {
                let ways = ["Marks and local queue".to_owned(), "Local queue only".to_owned()];
                if let Some(i) = select(ui, vec2(174.0, 32.0), Look::Field, &ways[c.unmarked as usize], "How priority works", true, &ways) {
                    self.save_routing(|c| c.unmarked = i == 1);
                }
            }
            if button(if self.view.probing { "Testing…" } else { "Run QoS Probe" }).enabled(!self.view.probing && over.is_some()).show(ui) && let Some((id, name)) = over {
                self.view.probing = true;
                self.later(routing::probe(id), |g, answer| {
                    g.view.probing = false;
                    match answer {
                        Ok(p) => g.view.probed = Some((name, p)),
                        Err(e) => g.problem = e,
                    }
                });
            }
        });
        self.view.probed = probed;
        if local {
            self.save_routing(|c| c.unmarked = true);
        }
    }

    /// Returns the chosen adapter or role.
    fn connection_select(&mut self, ui: &mut Ui, c: &Config, value: Option<&str>, name: &str, enabled: bool) -> Option<String> {
        let role = |id: &Option<String>| match id {
            Some(id) => self.adapters.iter().find(|a| a.adapter.id == *id).map_or("not connected".to_owned(), |a| label(a).to_owned()),
            None => "not chosen".into(),
        };
        let default = if c.setup.default.is_some() { format!("Default: {}", role(&c.setup.default)) } else { "Windows decides".into() };
        let mut all = vec![(PRIORITY.to_owned(), format!("Priority: {}", role(&c.setup.priority))), (DEFAULT.to_owned(), default.clone())];
        all.extend(self.adapters.iter().map(|a| (a.adapter.id.clone(), label(a).to_owned())));
        let id = match value { Some(DEFAULT) => c.setup.default.as_deref(), Some(PRIORITY) => c.setup.priority.as_deref(), v => v };
        add_dot(ui, self.color(id));
        let words = value.map_or(default, |v| all.iter().find(|a| a.0 == v).map_or("Not connected".into(), |a| a.1.clone()));
        let (ids, names): (Vec<_>, Vec<_>) = all.into_iter().unzip();
        select(ui, vec2(152.0, 28.0), Look::Field, &words, &format!("Connection for {name}"), enabled, &names).map(|i| ids[i].clone())
    }

    fn tier_select(ui: &mut Ui, value: Option<Tier>, effective: Tier, name: &str, on: bool) -> Option<Option<Tier>> {
        let fade = if on { 1.0 } else { 0.5 };
        let (tone, border) = match effective { Tier::Voice => (OK, OK.gamma_multiply(0.4)), Tier::Game => (MAIN, STRONG), _ => (DIM, SUBTLE) };
        let mut names = vec!["Automatic".to_owned()];
        names.extend(TIERS.map(|(_, short, name)| format!("{short}  {name}")));
        let hint = format!("Packet priority for {name}: {}{}{}", tier_of(effective).2, if value.is_some() { "" } else { ", chosen automatically" }, if on { "" } else { ". Quality of Service is off" });
        select(ui, vec2(56.0, 24.0), Look::Pill(tone.gamma_multiply(fade), border), tier_of(effective).1, &hint, true, &names).map(|i| i.checked_sub(1).map(|i| TIERS[i].0))
    }

    fn groups(&mut self, ui: &mut Ui, c: &Config) {
        if c.setup.groups.is_empty() {
            return;
        }
        rule(ui);
        ui.add_space(12.0);
        head("Groups").show(ui);
        ui.add_space(6.0);
        flow(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            for (i, g) in c.setup.groups.iter().enumerate() {
                t(&g.name).medium().show(ui);
                num(c.setup.rules.iter().filter(|r| r.group.as_ref() == Some(&g.name)).count().to_string()).dim().show(ui);
                let name = format!("the group {}", g.name);
                if let Some(a) = self.connection_select(ui, c, Some(&g.adapter), &name, true) {
                    self.save_routing(|c| c.setup.groups[i].adapter = a);
                }
                let effective = g.tier.unwrap_or(if g.adapter == PRIORITY { Tier::Game } else { Tier::Normal });
                if let Some(tier) = Self::tier_select(ui, g.tier, effective, &name, c.qos) {
                    self.save_routing(|c| c.setup.groups[i].tier = tier);
                }
                if icon_button(ui, Icon::X, &format!("Remove the group {}. Its programs keep their connection", g.name), false) {
                    self.save_routing(|c| {
                        c.setup.groups.remove(i);
                        for r in c.setup.rules.iter_mut().filter(|r| r.group.as_ref() == Some(&g.name)) {
                            (r.group, r.adapter) = (None, g.adapter.clone());
                        }
                    });
                }
                ui.add_space(24.0);
            }
        });
        ui.add_space(12.0);
    }

    /// Without a priority connection yet, the best one becomes it.
    fn pin(&mut self, exe: &str) {
        let best = self.adapters.iter().find(|a| a.best).or_else(|| self.adapters.iter().find(|a| a.adapter.is_online())).map(|a| a.adapter.id.clone());
        self.save_routing(|c| {
            c.setup.priority = c.setup.priority.take().or(best);
            join(&mut c.setup, exe, "");
            c.setup.rules.iter_mut().filter(|r| r.exe.eq_ignore_ascii_case(exe)).for_each(|r| r.adapter = PRIORITY.into());
        });
    }

    fn pick(&self, folder: bool) {
        let (title, kinds) = if folder { ("Choose the folder of a game or program", None) } else { ("Choose a program", Some(("Programs", &["exe"][..]))) };
        self.choose(folder, title, kinds, |g, paths| for p in paths {
            let exe = p.display().to_string();
            g.pin(&exe);
            g.view.open = Some(exe);
        });
    }

    fn programs(&mut self, ui: &mut Ui, r: &Routing) {
        rule(ui);
        ui.add_space(12.0);
        let (programs, c) = (self.programs.clone(), &r.config);
        let all = lines(&r.rules, &programs);
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
        area(ui, bar, "filter", row(), |ui| {
            Field { hint: "Search programs", label: "Search programs", ..Default::default() }.show(ui, Id::unique("programs"), &mut self.view.query, vec2(192.0, 32.0));
            ui.spacing_mut().item_spacing.x = 2.0;
            for (i, name) in TABS.iter().enumerate() {
                let (words, count) = (t(*name), num(all.iter().filter(|l| in_tab(l, i, &c.setup)).count().to_string()).size(11.0).dim());
                let on = self.view.tab == i;
                let w = words.width(ui);
                let (rect, r) = ui.allocate_exact_size(vec2(w + count.width(ui) + 26.0, 28.0), Sense::click());
                r.widget_info(|| WidgetInfo::selected(Role::ListItem, true, on, *name));
                if on {
                    ui.painter().rect_filled(rect, 6.0, HOVER);
                }
                let inner = rect.shrink2(vec2(10.0, 0.0));
                words.color(if on || r.hovered() { MAIN } else { DIM }).paint(ui, inner, Align::Min);
                count.paint(ui, inner, Align::Max);
                if r.clicked() {
                    self.view.tab = i;
                }
            }
        });
        area(ui, bar, "add", from_right(), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if button("Folder").icon(Icon::FolderPlus).show(ui) {
                self.pick(true);
            }
            if button("Program").icon(Icon::Plus).show(ui) {
                self.pick(false);
            }
        });
        ui.add_space(8.0);
        let query = self.view.query.trim().to_lowercase();
        let found = |l: &&Line| in_tab(l, self.view.tab, &c.setup) && (query.is_empty() || l.path.to_lowercase().contains(&query) || l.rule.and_then(|r| r.status.rule.group.as_ref()).is_some_and(|g| g.to_lowercase().contains(&query)));
        let shown: Vec<&Line> = all.iter().filter(found).collect();
        let fixed: f32 = COLUMNS.iter().map(|c| c.1 + GAP).sum();
        ScrollArea::horizontal().auto_shrink([false, true]).show(ui, |ui| {
            ui.set_min_width(fixed + 170.0);
            let (top, _) = ui.allocate_exact_size(vec2(ui.available_width(), 33.0), Sense::hover());
            for l in &shown {
                self.program(ui, l, c);
            }
            if shown.is_empty() {
                ui.add_space(24.0);
                ui.vertical_centered(|ui| {
                    t(if query.is_empty() { "No program here yet. Pin one that runs, or add a program or a game's folder.".into() } else { format!("Nothing matches \"{}\".", self.view.query) }).dim().show(ui);
                });
                ui.add_space(24.0);
            }
            // Painted last, so that it stays on top while the rows scroll below it.
            let y = top.top().max(ui.clip_rect().top()).min(ui.cursor().top() - 33.0);
            let top = Rect::from_min_size(pos2(top.left(), y), top.size());
            ui.painter().rect_filled(top, 0.0, CANVAS);
            hline(ui, top.x_range(), top.bottom() - 1.0);
            let mut x = top.right() - fixed;
            t("Program").size(12.0).dim().paint(ui, top, Align::Min);
            for (name, w, align) in COLUMNS {
                t(name).size(12.0).dim().paint(ui, Rect::from_min_size(pos2(x, top.top()), vec2(w, 33.0)), align);
                x += w + GAP;
            }
        });
    }

    fn icon(&mut self, ui: &Ui, path: &str, rect: Rect) {
        if !is_program(path) {
            return paint_icon(ui, Icon::Folder, rect.center(), 18.0, DIM);
        }
        match self.icons.get(path) {
            Some(Some(picture)) => {
                ui.painter().image(picture.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            Some(None) => paint_icon(ui, Icon::AppWindow, rect.center(), 20.0, DIM),
            None => {
                self.icons.insert(path.into(), None);
                let (path, ctx) = (path.to_owned(), ui.ctx().clone());
                let wanted = path.clone();
                self.later(async move { Ok(routing::icon(wanted).await) }, move |g, dots| {
                    if let Ok(Some(dots)) = dots && dots.len() == 32 * 32 * 4 {
                        let image = ColorImage::from_rgba_unmultiplied([32, 32], &dots);
                        g.icons.insert(path.clone(), Some(ctx.load_texture(path, image, TextureOptions::LINEAR)));
                    }
                });
            }
        }
    }

    fn program(&mut self, ui: &mut Ui, l: &Line, c: &Config) {
        let open = self.view.open.as_deref() == Some(l.path);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 41.0), Sense::hover());
        if ui.is_rect_visible(rect) {
            area(ui, rect, ("program", l.path), row(), |ui| self.program_row(ui, rect, l, c, open));
        }
        if open {
            let back = ui.painter().add(eframe::egui::Shape::Noop);
            let inner = Frame::new().inner_margin(eframe::egui::Margin::symmetric(28, 12)).show(ui, |ui| self.program_details(ui, l));
            let at = Rect::from_x_y_ranges(rect.x_range(), inner.response.rect.y_range());
            ui.painter().set(back, eframe::egui::Shape::rect_filled(at, 0.0, SURFACE));
            hline(ui, at.x_range(), at.bottom() - 1.0);
        }
    }

    fn program_row(&mut self, ui: &mut Ui, rect: Rect, l: &Line, c: &Config, open: bool) {
        let (view, name) = (l.rule, program_name(l.path));
        let rule = view.map(|v| &v.status.rule);
        let group = rule.and_then(|r| c.setup.groups.iter().find(|g| Some(&g.name) == r.group.as_ref()));
        let adapter = group.map(|g| g.adapter.as_str()).or(rule.map(|r| r.adapter.as_str()));
        let pinned = adapter == Some(PRIORITY);
        let r = ui.interact(rect, Id::unique(("program row", l.path)), Sense::click());
        r.widget_info(|| WidgetInfo::selected(Role::Button, true, open, name));
        ui.painter().rect_filled(rect, 0.0, fade(ui, r.id, ui.rect_contains_pointer(rect), CANVAS, HOVER));
        hline(ui, rect.x_range(), rect.bottom() - 1.0);
        if r.clicked() {
            self.view.open = if open { None } else { Some(l.path.to_owned()) };
        }
        self.program_menu(ui, &r, l, c, pinned, open);
        let fixed: f32 = COLUMNS.iter().map(|c| c.1 + GAP).sum();
        let mut x = rect.right() - fixed;
        let first = Rect::from_min_max(rect.min, pos2(x - GAP, rect.bottom() - 1.0));
        paint_icon(ui, if open { Icon::ChevronDown } else { Icon::ChevronRight }, pos2(first.left() + 7.0, first.center().y), 13.0, DIM);
        self.icon(ui, l.path, Rect::from_center_size(pos2(first.left() + 31.0, first.center().y), vec2(20.0, 20.0)));
        let state = view.and_then(|v| match v.status.state {
            State::Waiting => Some(("Offline, uses another", WARN)),
            State::Blocked => Some(("Offline, cut off", WARN)),
            State::Failed => Some(("Not working", BAD)),
            _ => None,
        });
        let running = view.is_some_and(|v| v.running || !l.live.is_empty());
        let mut words = t(name).medium().paint(ui, Rect::from_min_max(pos2(first.left() + 49.0, first.top()), first.max - vec2(if running { 16.0 } else { 0.0 }, 0.0)), Align::Min).right() + 8.0;
        if running {
            dot(ui, pos2(words + 4.0, first.center().y), OK);
            words += 16.0;
        }
        if let Some((text, tone)) = state {
            t(text).size(12.0).color(tone).paint(ui, Rect::from_min_max(pos2(words, first.top()), first.max), Align::Min);
        }
        ui.interact(first, r.id.with("path"), Sense::hover()).on_hover_text(l.path);

        let mut cell = |w: f32| {
            let at = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height() - 1.0));
            x += w + GAP;
            at
        };
        let exe = l.path;
        if let Some(a) = area(ui, cell(180.0), "connection", row(), |ui| self.connection_select(ui, c, adapter, name, group.is_none())) {
            self.save_rule(exe, |r| r.adapter = a);
        }
        let about = format!("Group of {name}");
        let now = rule.and_then(|r| r.group.as_deref()).unwrap_or("");
        let typed = area(ui, cell(92.0), "group", row(), |ui| self.edit(ui, Id::unique(("group", exe)), now, Field { hint: "–", label: &about, limit: 30, bare: true, ..Default::default() }, vec2(88.0, 28.0)));
        if let Some((g, true)) = typed && g.trim() != now {
            self.save_routing(|c| join(&mut c.setup, exe, g.trim()));
        }
        if let Some(tier) = area(ui, cell(68.0), "tier", row(), |ui| Self::tier_select(ui, rule.and_then(|r| r.tier), view.and_then(|v| v.status.effective).unwrap_or(Tier::Normal), name, c.qos)) {
            self.save_rule(exe, |r| r.tier = tier);
        }
        for v in [l.total(|p| p.rx), l.total(|p| p.tx)] {
            num(if v > 0 { speed(v) } else { "–".into() }).color(if v > 0 { MAIN } else { DIM }).paint(ui, cell(80.0), Align::Max);
        }
        num(l.total(|p| p.sockets as u64).to_string()).dim().paint(ui, cell(50.0), Align::Max);
        let at = cell(64.0);
        if let Some(rule) = rule {
            let at = Rect::from_center_size(at.center(), vec2(64.0, 24.0));
            let r = ui.interact(at, ui.scope_id().with("strict"), Sense::click());
            let words = if rule.strict { "Strict" } else { "Failover" };
            r.widget_info(|| WidgetInfo::selected(Role::Button, true, rule.strict, words));
            ui.painter().rect_stroke(at, 4.0, (1.0, if rule.strict { WARN.gamma_multiply(0.5) } else { SUBTLE }), eframe::egui::StrokeKind::Inside);
            t(words).size(12.0).color(if rule.strict { WARN } else if r.hovered() { MAIN } else { DIM }).paint(ui, at, Align::Center);
            let about = if rule.strict { "Strict: without its connection the program gets no internet" } else { "Failover: without its connection the program uses another, and returns when it is back" };
            if r.on_hover_text(about).clicked() {
                self.save_rule(exe, |r| r.strict = !r.strict);
            }
        }
        area(ui, cell(56.0), "pin", from_right(), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if rule.is_some() && icon_button(ui, if pinned { Icon::PinOff } else { Icon::X }, &format!("Remove the rule for {name}"), false) {
                self.drop_rule(exe);
            }
            if !pinned && icon_button(ui, Icon::Pin, &format!("Pin {name} to the priority connection"), false) {
                self.pin(exe);
            }
        });
    }

    fn program_menu(&mut self, ui: &Ui, on: &Response, l: &Line, c: &Config, pinned: bool, open: bool) {
        context(ui, on, |ui| {
            let (exe, rule) = (l.path, l.rule.map(|v| &v.status.rule));
            if !pinned && item(ui, Icon::Pin, "Pin to the priority connection").clicked() {
                self.pin(exe);
            }
            for a in self.adapters.clone().iter().filter(|a| a.adapter.is_online()) {
                if rule.is_none_or(|r| r.adapter != a.adapter.id || r.group.is_some()) && item(ui, Icon::Network, &format!("Use {}", label(a))).clicked() {
                    self.save_rule(exe, |r| (r.adapter, r.group) = (a.adapter.id.clone(), None));
                }
            }
            for g in c.setup.groups.iter().filter(|g| rule.is_none_or(|r| r.group.as_ref() != Some(&g.name))) {
                if item(ui, Icon::Group, &format!("Move to the group {}", g.name)).clicked() {
                    self.save_routing(|c| join(&mut c.setup, exe, &g.name));
                }
            }
            if let Some(r) = rule {
                divider(ui);
                if item(ui, if r.strict { Icon::Unlock } else { Icon::Lock }, if r.strict { "Use another connection if offline" } else { "No internet if its connection is offline" }).clicked() {
                    self.save_rule(exe, |r| r.strict = !r.strict);
                }
                if item(ui, Icon::ArrowDownToLine, if r.game { "Let downloads share its connection" } else { "Keep downloads off its connection" }).clicked() {
                    self.save_rule(exe, |r| r.game = !r.game);
                }
            }
            divider(ui);
            if item(ui, Icon::Info, if open { "Close details" } else { "Details" }).clicked() {
                self.view.open = (!open).then(|| exe.to_owned());
            }
            if item(ui, Icon::FolderOpen, "Show in folder").clicked() {
                self.settle(opener::reveal(exe).map_err(text));
            }
            if item(ui, Icon::Copy, "Copy path").clicked() {
                ui.ctx().copy_text(exe.into());
            }
            if rule.is_some() {
                divider(ui);
                if danger(ui, Icon::Trash2, "Remove the rule").clicked() {
                    self.drop_rule(exe);
                }
            }
        });
    }

    fn program_details(&mut self, ui: &mut Ui, l: &Line) {
        let name = program_name(l.path);
        num(match l.live[..] { [p] => format!("{}   PID {}", l.path, p.pid), _ => l.path.into() }).dim().select(ui);
        if let Some(why) = l.rule.and_then(|v| v.status.why.as_ref()) {
            t(why).color(BAD).select(ui);
        }
        let rule = l.rule.map(|v| &v.status.rule);
        ui.scope(|ui| {
            ui.set_max_width(ui.available_width().min(640.0));
            let (children, game) = (rule.is_some_and(|r| r.children), rule.is_some_and(|r| r.game));
            split(ui, 28.0, 6.0, |ui| {
                t("Include programs that it starts").show(ui);
                t("For launchers like Steam, Epic or Riot. A game is remembered from its first start on, and browsers are left out.").dim().wrap(ui);
            }, |ui| if switch(ui, children, &format!("Include programs that {name} starts")) {
                self.save_rule(l.path, |r| r.children = !children);
            });
            split(ui, 28.0, 6.0, |ui| {
                t("Keep downloads off its connection").show(ui);
                t("NetForge's downloads move to your other connections while it runs, or wait.").dim().wrap(ui);
            }, |ui| if switch(ui, game, &format!("Keep downloads off the connection of {name}")) {
                self.save_rule(l.path, |r| r.game = !game);
            });
            if let Some(guard) = l.rule.and_then(|v| v.anti_cheat) {
                t(format!("Uses {guard}. NetForge doesn't touch the game, but {guard} runs as a program of its own and doesn't follow this rule.")).dim().wrap(ui);
            }
        });
        if let Some(v) = l.rule.filter(|v| v.status.programs.len() > 1 || v.status.programs.first() != Some(&v.status.rule.exe)) {
            let all = &v.status.programs;
            ui.add_space(8.0);
            t(if all.is_empty() { "No program found in this folder yet".into() } else { format!("Covers {} programs", all.len()) }).dim().show(ui);
            ScrollArea::vertical().id_salt("covered").max_height(128.0).show_rows(ui, 20.0, all.len(), |ui, rows| {
                for p in &all[rows] {
                    num(p).show(ui);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(exe: &str, adapter: &str) -> Rule {
        Rule { exe: exe.into(), adapter: adapter.into(), ..Default::default() }
    }

    #[test]
    fn profiles_change_only_pinned_programs() {
        let s = Setup { rules: vec![rule("a", PRIORITY), rule("b", DEFAULT)], ..Default::default() };
        let alone = READY[0].2(s);
        assert!(alone.rules[0].strict && alone.rules[0].game && !alone.rules[1].strict);
        let stream = READY[2].2(READY[2].2(alone));
        assert_eq!((stream.groups.len(), stream.rules[0].strict, stream.rules[0].game), (1, false, true));
    }

    #[test]
    fn groups_start_with_their_first_program() {
        let mut s = Setup { rules: vec![rule("A.exe", PRIORITY)], ..Default::default() };
        join(&mut s, "a.EXE", "Games");
        join(&mut s, "b.exe", "Games");
        assert_eq!((s.groups.len(), s.groups[0].adapter.as_str(), s.rules.len()), (1, PRIORITY, 2));
        join(&mut s, "b.exe", "");
        assert_eq!(s.rules[1].group, None);
    }
}
