//! Colours, type and the small controls that all pages share.

use std::sync::Arc;

use eframe::egui::epaint::text::VariationCoords;
use eframe::egui::text::{LayoutJob, TextWrapping};
use eframe::egui::{
    self, Align, Align2, Color32, Context, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Frame, Galley, Id, Key, Label, Layout, Margin, Modifiers, Popup, Pos2, Rect, Response, ScrollArea, Sense,
    SetOpenCommand, Shadow, Shape, Stroke, StrokeKind, TextEdit, TextFormat, Ui, UiBuilder, Vec2, ViewportCommand, WidgetInfo, Role, pos2, vec2,
};
pub use lucide_icons::Icon;

pub const CANVAS: Color32 = Color32::from_rgb(0x07, 0x08, 0x0a);
pub const SURFACE: Color32 = Color32::from_rgb(0x0d, 0x0e, 0x11);
pub const ELEVATED: Color32 = Color32::from_rgb(0x12, 0x14, 0x18);
pub const HOVER: Color32 = Color32::from_rgb(0x18, 0x1b, 0x21);
pub const SUBTLE: Color32 = Color32::from_rgba_premultiplied(18, 18, 18, 18);
pub const STRONG: Color32 = Color32::from_rgba_premultiplied(36, 36, 36, 36);
const TOP: Color32 = Color32::from_rgba_premultiplied(13, 13, 13, 13);
pub const MAIN: Color32 = Color32::from_rgb(0xe6, 0xe8, 0xeb);
pub const DIM: Color32 = Color32::from_rgb(0x8d, 0x92, 0x9b);
pub const OK: Color32 = Color32::from_rgb(0x4a, 0xde, 0x80);
pub const WARN: Color32 = Color32::from_rgb(0xfb, 0xbf, 0x24);
pub const BAD: Color32 = Color32::from_rgb(0xf8, 0x71, 0x71);
pub const IDLE: Color32 = Color32::from_rgb(0x4b, 0x50, 0x59);

const MOTION: f32 = 0.14;

pub fn setup(ctx: &Context) {
    let mut fonts = FontDefinitions::empty();
    let mut add = |name: &str, bytes: &'static [u8], variable: bool| {
        let mut data = FontData::from_static(bytes);
        if variable {
            data.tweak.coords = VariationCoords::new([(b"wght", 400.0)]);
        }
        fonts.font_data.insert(name.into(), Arc::new(data));
    };
    add("inter", include_bytes!("../assets/inter-latin.ttf"), true);
    add("inter-ext", include_bytes!("../assets/inter-ext.ttf"), true);
    add("mono", include_bytes!("../assets/mono-latin.ttf"), true);
    add("icons", lucide_icons::LUCIDE_FONT_BYTES, false);
    let list = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    fonts.families.insert(FontFamily::Proportional, list(&["inter", "inter-ext"]));
    fonts.families.insert(FontFamily::Monospace, list(&["mono", "inter", "inter-ext"]));
    fonts.families.insert(FontFamily::Name("icons".into()), list(&["icons"]));
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.animation_time = MOTION;
        s.interaction.selectable_labels = false;
        s.interaction.tooltip_delay = 0.5;
        s.spacing.item_spacing = vec2(8.0, 0.0);
        s.spacing.interact_size = vec2(20.0, 20.0);
        s.spacing.menu_margin = Margin::same(4);
        s.spacing.scroll.bar_width = 5.0;
        s.spacing.scroll.floating_width = 4.0;
        s.spacing.scroll.foreground_color = true;
        let v = &mut s.visuals;
        v.override_text_color = Some(MAIN);
        (v.panel_fill, v.window_fill, v.extreme_bg_color) = (CANVAS, ELEVATED, ELEVATED);
        (v.window_stroke, v.window_corner_radius, v.menu_corner_radius) = (Stroke::new(1.0, STRONG), CornerRadius::same(8), CornerRadius::same(8));
        (v.window_shadow, v.popup_shadow) = (Shadow::NONE, Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(120) });
        v.selection.bg_fill = Color32::from_rgb(0x3a, 0x40, 0x4b);
        v.text_cursor.stroke = Stroke::new(1.0, MAIN);
        for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = CornerRadius::same(6);
        }
        v.widgets.inactive.fg_stroke.color = Color32::from_gray(90);
    });
}

/// A piece of text with its look.
#[derive(Clone)]
pub struct Text {
    text: String,
    size: f32,
    weight: f32,
    color: Color32,
    mono: bool,
    tight: bool,
}

pub fn t(text: impl Into<String>) -> Text {
    Text { text: text.into(), size: 13.0, weight: 400.0, color: MAIN, mono: false, tight: false }
}

/// Numbers, in a font where all digits are equally wide.
pub fn num(text: impl Into<String>) -> Text {
    Text { mono: true, size: 12.0, ..t(text) }
}

pub fn head(text: impl Into<String>) -> Text {
    Text { weight: 600.0, tight: true, ..t(text) }
}

impl Text {
    pub fn size(self, size: f32) -> Self {
        Text { size, ..self }
    }

    pub fn medium(self) -> Self {
        Text { weight: 500.0, ..self }
    }

    pub fn color(self, color: Color32) -> Self {
        Text { color, ..self }
    }

    pub fn dim(self) -> Self {
        self.color(DIM)
    }

    fn format(&self) -> TextFormat {
        TextFormat {
            font_id: FontId::new(self.size, if self.mono { FontFamily::Monospace } else { FontFamily::Proportional }),
            extra_letter_spacing: if self.tight { -0.02 * self.size } else { 0.0 },
            line_height: Some(20.0),
            color: self.color,
            coords: VariationCoords::new([(b"wght", self.weight)]),
            ..Default::default()
        }
    }

    pub fn job(&self) -> LayoutJob {
        LayoutJob::single_section(self.text.clone(), self.format())
    }

    /// One line, cut off with "…" where it doesn't fit.
    pub fn line(&self, ui: &Ui, width: f32) -> Arc<Galley> {
        let wrap = TextWrapping { max_width: width.max(0.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        ui.painter().layout_job(LayoutJob { wrap, ..self.job() })
    }

    pub fn block(&self, ui: &Ui, width: f32) -> Arc<Galley> {
        ui.painter().layout_job(LayoutJob { wrap: TextWrapping::wrap_at_width(width), ..self.job() })
    }

    pub fn width(&self, ui: &Ui) -> f32 {
        self.line(ui, f32::INFINITY).size().x
    }

    /// Paints into a box, in its vertical middle. Returns where the text is.
    pub fn paint(&self, ui: &Ui, rect: Rect, align: Align) -> Rect {
        let galley = self.line(ui, rect.width());
        let at = Align2([align, Align::Center]).align_size_within_rect(galley.size(), rect);
        ui.painter().galley(at.min, galley, self.color);
        at
    }

    pub fn show(&self, ui: &mut Ui) -> Response {
        ui.add(Label::new(self.job()).truncate())
    }

    pub fn wrap(&self, ui: &mut Ui) -> Response {
        ui.add(Label::new(self.job()).wrap())
    }

    /// Can be marked with the mouse, and copied with a right-click.
    pub fn select(&self, ui: &mut Ui) -> Response {
        let r = ui.add(Label::new(self.job()).wrap().selectable(true));
        context(ui, &r, |ui| {
            if item(ui, Icon::Copy, "Copy").clicked() {
                ui.ctx().copy_text(self.text.clone());
            }
        });
        r
    }
}

pub fn paint_icon(ui: &Ui, icon: Icon, center: Pos2, size: f32, color: Color32) {
    ui.painter().text(center, Align2::CENTER_CENTER, icon.unicode(), FontId::new(size, FontFamily::Name("icons".into())), color);
}

pub fn fade(ui: &Ui, id: Id, on: bool, from: Color32, to: Color32) -> Color32 {
    from.lerp_to_gamma(to, ui.ctx().animate_bool_with_time(id, on, MOTION))
}

fn focus(ui: &Ui, r: &Response) {
    if r.has_focus() {
        ui.painter().rect_stroke(r.rect.expand(1.0), 6.0, Stroke::new(1.0, Color32::from_white_alpha(153)), StrokeKind::Outside);
    }
}

pub fn hline(ui: &Ui, x: egui::Rangef, y: f32) {
    ui.painter().hline(x, y.round() + 0.5, Stroke::new(1.0, SUBTLE));
}

/// A line across the whole width, and a step down.
pub fn rule(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    hline(ui, r.x_range(), r.top());
}

/// A part of the window at a fixed place. What doesn't fit is cut off.
pub fn area<R>(ui: &mut Ui, rect: Rect, salt: impl std::hash::Hash + std::fmt::Debug, layout: Layout, add: impl FnOnce(&mut Ui) -> R) -> R {
    let mut child = ui.new_child(UiBuilder::new().scope_id(ui.scope_id().with(Id::unique(salt))).max_rect(rect).layout(layout));
    child.shrink_clip_rect(rect.expand(2.0));
    add(&mut child)
}

pub fn down() -> Layout {
    Layout::top_down(Align::Min)
}

pub fn row() -> Layout {
    Layout::left_to_right(Align::Center)
}

pub fn from_right() -> Layout {
    Layout::right_to_left(Align::Center)
}

pub fn card(ui: &Ui, rect: Rect) {
    ui.painter().rect(rect, 8.0, SURFACE, Stroke::new(1.0, SUBTLE), StrokeKind::Inside);
    ui.painter().hline(rect.x_range().shrink(7.0), rect.top() + 1.5, Stroke::new(1.0, TOP));
}

/// A card at a fixed place that is as high as what is in it.
pub fn fit_card(ui: &mut Ui, salt: impl std::hash::Hash + std::fmt::Debug, at: Pos2, width: f32, add: impl FnOnce(&mut Ui)) -> Rect {
    let (back, top) = (ui.painter().add(Shape::Noop), ui.painter().add(Shape::Noop));
    let mut child = ui.new_child(UiBuilder::new().scope_id(ui.scope_id().with(Id::unique(salt))).max_rect(Rect::from_min_size(at, vec2(width, 4000.0))).layout(down()));
    add(&mut child);
    let rect = Rect::from_min_size(at, vec2(width, child.min_rect().height()));
    ui.painter().set(back, egui::epaint::RectShape::new(rect, 8.0, SURFACE, Stroke::new(1.0, SUBTLE), StrokeKind::Inside));
    ui.painter().set(top, Shape::hline(rect.x_range().shrink(7.0), rect.top() + 1.5, Stroke::new(1.0, TOP)));
    rect
}

pub fn dot(ui: &Ui, center: Pos2, color: Color32) {
    ui.painter().circle_filled(center, 4.0, color);
}

pub fn add_dot(ui: &mut Ui, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(8.0, 20.0), Sense::hover());
    dot(ui, r.center(), color);
}

pub fn kbd(ui: &mut Ui, text: &str) {
    let text = num(text).size(11.0).dim();
    let (r, _) = ui.allocate_exact_size(vec2((text.width(ui) + 10.0).max(20.0), 20.0), Sense::hover());
    ui.painter().rect(r, 4.0, HOVER, Stroke::new(1.0, STRONG), StrokeKind::Inside);
    text.paint(ui, r, Align::Center);
}

pub struct Button<'a> {
    icon: Option<Icon>,
    text: &'a str,
    enabled: bool,
    height: f32,
}

pub fn button(text: &str) -> Button<'_> {
    Button { icon: None, text, enabled: true, height: 32.0 }
}

impl Button<'_> {
    pub fn icon(self, icon: Icon) -> Self {
        Button { icon: Some(icon), ..self }
    }

    pub fn enabled(self, enabled: bool) -> Self {
        Button { enabled, ..self }
    }

    pub fn height(self, height: f32) -> Self {
        Button { height, ..self }
    }

    pub fn show(self, ui: &mut Ui) -> bool {
        let dim = if self.enabled { 1.0 } else { 0.5 };
        let text = t(self.text).medium().color(MAIN.gamma_multiply(dim));
        let extra = if self.icon.is_some() { 20.0 } else { 0.0 };
        let (rect, r) = ui.allocate_exact_size(vec2(text.width(ui) + extra + 26.0, self.height), if self.enabled { Sense::click() } else { Sense::hover() });
        r.widget_info(|| WidgetInfo::labeled(Role::Button, self.enabled, self.text));
        let hot = self.enabled && r.hovered();
        ui.painter().rect(rect, 6.0, fade(ui, r.id, hot, ELEVATED, HOVER).gamma_multiply(dim), Stroke::new(1.0, if hot { STRONG } else { SUBTLE }), StrokeKind::Inside);
        ui.painter().hline(rect.x_range().shrink(5.0), rect.top() + 1.5, Stroke::new(1.0, TOP));
        let mut inner = rect.shrink2(vec2(13.0, 0.0));
        if let Some(icon) = self.icon {
            paint_icon(ui, icon, pos2(inner.left() + 7.0, inner.center().y), 14.0, MAIN.gamma_multiply(dim));
            inner.min.x += extra;
        }
        text.paint(ui, inner, Align::Center);
        focus(ui, &r);
        r.clicked()
    }
}

/// Text that acts like a button, such as "Save current".
pub fn quiet(ui: &mut Ui, icon: Option<Icon>, text: &str) -> Response {
    let (words, extra) = (t(text).dim(), if icon.is_some() { 20.0 } else { 0.0 });
    let (rect, r) = ui.allocate_exact_size(vec2(words.width(ui) + extra, 24.0), Sense::click());
    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, text));
    let color = fade(ui, r.id, r.hovered(), DIM, MAIN);
    if let Some(icon) = icon {
        paint_icon(ui, icon, pos2(rect.left() + 7.0, rect.center().y), 14.0, color);
    }
    words.color(color).paint(ui, Rect::from_min_max(pos2(rect.left() + extra, rect.top()), rect.max), Align::Min);
    focus(ui, &r);
    r
}

pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str, pressed: bool) -> bool {
    let (rect, r) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::Button, true, pressed, label));
    let on = pressed || r.hovered();
    ui.painter().rect_filled(rect, 6.0, fade(ui, r.id, on, Color32::TRANSPARENT, HOVER));
    paint_icon(ui, icon, rect.center(), 15.0, fade(ui, r.id, on, DIM, MAIN));
    focus(ui, &r);
    r.on_hover_text(label).clicked()
}

/// A choice among a few, drawn as a frame around a word.
pub fn chip(ui: &mut Ui, text: &str, on: bool, width: Option<f32>, mono: bool) -> Response {
    let words = if mono { num(text) } else { t(text) };
    let (rect, r) = ui.allocate_exact_size(vec2(width.unwrap_or_else(|| words.width(ui) + 22.0), if mono { 32.0 } else { 28.0 }), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::ListItem, true, on, text));
    let border = if on { MAIN } else if r.hovered() { STRONG } else { SUBTLE };
    ui.painter().rect_stroke(rect, 6.0, Stroke::new(1.0, border), StrokeKind::Inside);
    words.color(if on || r.hovered() { MAIN } else { DIM }).paint(ui, rect, Align::Center);
    focus(ui, &r);
    r
}

/// A small badge, such as "CS4". Returns its click.
pub fn pill(ui: &mut Ui, text: &str, color: Color32, border: Color32, fill: Color32, sense: Sense) -> Response {
    let words = num(text).size(10.0).color(color);
    let (rect, r) = ui.allocate_exact_size(vec2(words.width(ui) + 14.0, 20.0), sense);
    ui.painter().rect(rect, 4.0, fill, Stroke::new(1.0, border), StrokeKind::Inside);
    words.paint(ui, rect, Align::Center);
    focus(ui, &r);
    r
}

/// True when the user flips it.
pub fn switch(ui: &mut Ui, on: bool, label: &str) -> bool {
    let (rect, r) = ui.allocate_exact_size(vec2(28.0, 16.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, on, label));
    let at = ui.ctx().animate_bool_with_time(r.id, on, MOTION);
    ui.painter().rect(rect, 8.0, ELEVATED.lerp_to_gamma(MAIN, at), Stroke::new(1.0, STRONG), StrokeKind::Inside);
    ui.painter().circle_filled(pos2(rect.left() + 8.0 + 12.0 * at, rect.center().y), 6.0, DIM.lerp_to_gamma(CANVAS, at));
    focus(ui, &r);
    r.on_hover_text(label).clicked()
}

pub fn checkbox(ui: &mut Ui, on: bool, label: &str) -> bool {
    let (rect, r) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, on, label));
    ui.painter().rect(rect, 3.0, if on { MAIN } else { ELEVATED }, Stroke::new(1.0, if r.hovered() { DIM } else { IDLE }), StrokeKind::Inside);
    if on {
        paint_icon(ui, Icon::Check, rect.center(), 11.0, CANVAS);
    }
    focus(ui, &r);
    r.clicked()
}

/// A rail with steps from 0 to `last`. Returns a new step.
pub fn slider(ui: &mut Ui, width: f32, at: usize, last: usize, label: &str) -> Option<usize> {
    let (rect, mut r) = ui.allocate_exact_size(vec2(width, 20.0), Sense::click_and_drag());
    let rail = Rect::from_center_size(rect.center(), vec2(width - 12.0, 5.0));
    let mut next = at;
    if (r.dragged() || r.clicked()) && let Some(p) = r.interact_pointer_pos() {
        next = (((p.x - rail.left()) / rail.width()).clamp(0.0, 1.0) * last as f32).round() as usize;
    }
    if r.has_focus() {
        let steps = |k| ui.input_mut(|i| i.count_and_consume_key(Modifiers::NONE, k));
        next = (next + steps(Key::ArrowRight)).min(last).saturating_sub(steps(Key::ArrowLeft));
    }
    if next != at {
        r.mark_changed();
    }
    r.widget_info(|| WidgetInfo::slider(true, next as f64, label));
    let x = rail.left() + rail.width() * next as f32 / last as f32;
    ui.painter().rect_filled(rail, 2.5, Color32::from_rgb(0x3b, 0x3d, 0x42));
    ui.painter().rect_filled(Rect::from_min_max(rail.min, pos2(x, rail.bottom())), 2.5, Color32::from_rgb(0xc9, 0xcc, 0xd1));
    ui.painter().circle_filled(pos2(x, rail.center().y), if r.hovered() { 7.0 } else { 6.5 }, MAIN);
    focus(ui, &r);
    (next != at).then_some(next)
}

const STEPS: [u64; 17] = [100_000, 250_000, 500_000, 1_000_000, 2_000_000, 3_000_000, 5_000_000, 8_000_000, 10_000_000, 15_000_000, 20_000_000, 30_000_000, 50_000_000, 75_000_000, 100_000_000, 150_000_000, 250_000_000];

/// Bytes per second; 0, at the right end, means no cap.
pub fn cap_slider(ui: &mut Ui, value: u64, label: &str) -> Option<u64> {
    let at = if value == 0 { STEPS.len() } else { STEPS.iter().position(|s| *s >= value).unwrap_or(STEPS.len() - 1) };
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 28.0), row(), |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let next = slider(ui, ui.available_width() - 88.0, at, STEPS.len(), label);
        let (r, _) = ui.allocate_exact_size(vec2(80.0, 20.0), Sense::hover());
        num(if value == 0 { "No cap".into() } else { format!("{} MB/s", value as f64 / 1e6) }).paint(ui, r, Align::Max);
        next.map(|n| STEPS.get(n).copied().unwrap_or(0))
    }).inner
}

pub struct Field<'a> {
    pub hint: &'a str,
    pub label: &'a str,
    pub mono: bool,
    pub secret: bool,
    pub enabled: bool,
    pub limit: usize,
    /// Without a frame until the mouse is over it.
    pub bare: bool,
    pub weight: f32,
}

impl Default for Field<'_> {
    fn default() -> Self {
        Field { hint: "", label: "", mono: false, secret: false, enabled: true, limit: usize::MAX, bare: false, weight: 400.0 }
    }
}

impl Field<'_> {
    pub fn show(self, ui: &mut Ui, id: Id, text: &mut String, size: Vec2) -> Response {
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let focused = ui.memory(|m| m.has_focus(id));
        let over = ui.rect_contains_pointer(rect);
        let (fill, border) = if focused { (ELEVATED, STRONG) } else if self.bare { (Color32::TRANSPARENT, if over { SUBTLE } else { Color32::TRANSPARENT }) } else { (ELEVATED, SUBTLE) };
        ui.painter().rect(rect, 6.0, fill, Stroke::new(1.0, border), StrokeKind::Inside);
        let pad = if self.bare { 7.0 } else { 9.0 };
        self.inside(ui, id, text, rect.shrink2(vec2(pad, 1.0)))
    }

    /// Only the text, for fields that share their frame with something else.
    pub fn inside(self, ui: &mut Ui, id: Id, text: &mut String, rect: Rect) -> Response {
        let look = Text { weight: self.weight, color: if self.enabled { MAIN } else { DIM }, ..if self.mono { num("") } else { t("") } };
        let hint = if self.bare && self.weight > 400.0 { look.clone() } else { look.clone().dim() };
        let mut layout = |ui: &Ui, buf: &dyn egui::TextBuffer, _: f32| {
            let shown = if self.secret { "•".repeat(buf.as_str().chars().count()) } else { buf.as_str().to_owned() };
            ui.painter().layout_job(LayoutJob { text: shown.clone(), ..LayoutJob::single_section(shown, look.format()) })
        };
        let edit = TextEdit::singleline(text).id(id).frame(Frame::NONE).margin(Margin::ZERO).hint_text(Text { text: self.hint.into(), ..hint }.job()).password(self.secret).char_limit(self.limit).desired_width(rect.width()).align(Align2::LEFT_CENTER)
            .min_size(vec2(rect.width(), 20.0)).interactive(self.enabled).layouter(&mut layout);
        let at = Rect::from_center_size(rect.center(), vec2(rect.width(), 20.0));
        let r = area(ui, at, id, down(), |ui| ui.put(at, edit));
        if !self.label.is_empty() {
            let (label, value) = (self.label, if self.secret { String::new() } else { text.clone() });
            r.widget_info(|| WidgetInfo { label: Some(label.into()), ..WidgetInfo::text_edit(self.enabled, String::new(), value.clone(), self.hint) });
        }
        let act = |ui: &Ui, what| {
            ui.memory_mut(|m| m.request_focus(id));
            ui.ctx().send_viewport_cmd(what);
        };
        context(ui, &r, |ui| {
            if !self.secret && item(ui, Icon::Scissors, "Cut").clicked() {
                act(ui, ViewportCommand::RequestCut);
            }
            if !self.secret && item(ui, Icon::Copy, "Copy").clicked() {
                act(ui, ViewportCommand::RequestCopy);
            }
            if item(ui, Icon::ClipboardPaste, "Paste").clicked() {
                act(ui, ViewportCommand::RequestPaste);
            }
            if item(ui, Icon::TextSelect, "Select all").clicked() && let Some(mut state) = TextEdit::load_state(ui.ctx(), id) {
                let all = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(text.chars().count()));
                state.cursor.set_char_range(Some(all));
                TextEdit::store_state(ui.ctx(), id, state);
                ui.memory_mut(|m| m.request_focus(id));
            }
        });
        r
    }
}

pub fn menu_frame() -> Frame {
    Frame::new().fill(ELEVATED).stroke(Stroke::new(1.0, STRONG)).corner_radius(8).inner_margin(4).shadow(Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(120) })
}

/// A right-click menu for everything in the response's box, also over the buttons in it.
pub fn context(ui: &Ui, on: &Response, add: impl FnOnce(&mut Ui)) {
    let hit = ui.rect_contains_pointer(on.rect) && ui.input(|i| i.pointer.secondary_clicked());
    Popup::context_menu(on).id(on.id.with("context")).open_memory(hit.then_some(SetOpenCommand::Bool(true))).frame(menu_frame()).show(|ui| {
        // As wide as the longest line was the last time.
        let id = on.id.with("width");
        let width = ui.data(|d| d.get_temp(id)).unwrap_or(190.0_f32);
        ui.set_max_width(width);
        add(ui);
        let now = ui.min_rect().width();
        if now > width {
            ui.data_mut(|d| d.insert_temp(id, now));
            ui.ctx().request_repaint();
        }
    });
}

fn menu_row(ui: &mut Ui, icon: Option<Icon>, text: &str, color: Color32) -> Response {
    let words = t(text).color(color);
    let left = if icon.is_some() { 32.0 } else { 10.0 };
    let (rect, r) = ui.allocate_exact_size(vec2((words.width(ui) + left + 14.0).max(ui.available_width()), 30.0), Sense::click());
    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, text));
    if r.hovered() || r.has_focus() {
        ui.painter().rect_filled(rect, 5.0, HOVER);
    }
    if let Some(icon) = icon {
        paint_icon(ui, icon, pos2(rect.left() + 17.0, rect.center().y), 14.0, if color == MAIN { DIM } else { color });
    }
    words.paint(ui, Rect::from_min_max(pos2(rect.left() + left, rect.top()), rect.max), Align::Min);
    r
}

pub fn item(ui: &mut Ui, icon: Icon, text: &str) -> Response {
    menu_row(ui, Some(icon), text, MAIN)
}

/// For what can't be undone.
pub fn danger(ui: &mut Ui, icon: Icon, text: &str) -> Response {
    menu_row(ui, Some(icon), text, BAD)
}

pub fn divider(ui: &mut Ui) {
    ui.add_space(4.0);
    rule(ui);
    ui.add_space(4.0);
}

pub enum Look {
    Field,
    Number,
    /// Small and centred, in this colour and with this border.
    Pill(Color32, Color32),
}

/// A list that opens on a click. Returns the chosen line.
pub fn select(ui: &mut Ui, size: Vec2, look: Look, text: &str, label: &str, enabled: bool, options: &[String]) -> Option<usize> {
    let (rect, r) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    r.widget_info(|| WidgetInfo { current_text_value: Some(text.into()), ..WidgetInfo::labeled(Role::ComboBox, enabled, label) });
    let dim = if enabled { 1.0 } else { 0.6 };
    match look {
        Look::Pill(color, border) => {
            ui.painter().rect_stroke(rect, 4.0, Stroke::new(1.0, if r.hovered() { STRONG } else { border }), StrokeKind::Inside);
            num(text).size(11.0).color(color).paint(ui, rect, Align::Center);
        }
        _ => {
            ui.painter().rect(rect, 6.0, ELEVATED, Stroke::new(1.0, if r.hovered() && enabled { STRONG } else { SUBTLE }), StrokeKind::Inside);
            let words = if matches!(look, Look::Number) { num(text) } else { t(text) };
            words.color(MAIN.gamma_multiply(dim)).paint(ui, Rect::from_min_max(rect.min + vec2(9.0, 0.0), rect.max - vec2(22.0, 0.0)), Align::Min);
            paint_icon(ui, Icon::ChevronDown, pos2(rect.right() - 13.0, rect.center().y), 12.0, DIM);
        }
    }
    focus(ui, &r);
    let mut chosen = None;
    Popup::menu(&r).gap(4.0).frame(menu_frame()).show(|ui| {
        ui.set_min_width(size.x - 8.0);
        ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
            for (i, o) in options.iter().enumerate() {
                if menu_row(ui, None, o, MAIN).clicked() {
                    chosen = Some(i);
                }
            }
        });
    });
    chosen
}

/// Text on the left and controls on the right, with a line below. The controls stay in the middle of the row.
pub fn setting(ui: &mut Ui, title: Option<&str>, about: &str, right: f32, add: impl FnOnce(&mut Ui)) {
    split(ui, right, 12.0, |ui| {
        if let Some(title) = title {
            t(title).medium().wrap(ui);
        }
        if !about.is_empty() {
            t(about).dim().wrap(ui);
        }
    }, add);
    rule(ui);
}

pub fn split(ui: &mut Ui, right: f32, pad: f32, left: impl FnOnce(&mut Ui), add: impl FnOnce(&mut Ui)) {
    let (top, w) = (ui.cursor().min, ui.available_width());
    let mut l = ui.new_child(UiBuilder::new().id_salt("left").max_rect(Rect::from_min_size(top + vec2(0.0, pad), vec2(w - right - 32.0, 2000.0))).layout(down()));
    left(&mut l);
    let h = (l.min_rect().height() + 2.0 * pad).max(32.0);
    let at = Rect::from_min_size(pos2(top.x + w - right, top.y), vec2(right, h));
    let mut r = ui.new_child(UiBuilder::new().id_salt("right").max_rect(at).layout(from_right()));
    add(&mut r);
    ui.allocate_rect(Rect::from_min_size(top, vec2(w, h)), Sense::hover());
}

/// Lines up small controls, and goes on below when they don't fit.
pub fn flow(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = 28.0;
        ui.horizontal_wrapped(add);
    });
}

/// Lays cards out in columns of at least `min`. Gives the boxes' left edges and width.
pub fn columns(width: f32, min: f32, gap: f32) -> (usize, f32) {
    let n = (((width + gap) / (min + gap)).floor() as usize).max(1);
    (n, (width - gap * (n - 1) as f32) / n as f32)
}

pub fn hand(r: Response) -> Response {
    r.on_hover_cursor(CursorIcon::PointingHand)
}
