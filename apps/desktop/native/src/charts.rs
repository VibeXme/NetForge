//! The small pictures, drawn straight onto the window.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use dl_engine::ChunkView;
use eframe::egui::{Color32, Mesh, Rect, Shape, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::kit::DIM;

const EMPTY: Color32 = Color32::from_rgba_premultiplied(20, 20, 20, 20);

fn part(c: &ChunkView) -> f32 {
    c.size.filter(|s| *s > 0).map_or(1.0, |s| c.done as f32 / s as f32)
}

/// Each part of the file in the colour of the adapter that loaded it.
pub fn chunk_bar(ui: &Ui, rect: Rect, chunks: &[ChunkView], color: impl Fn(Option<&str>) -> Color32) {
    ui.painter().rect_filled(rect, 0.0, EMPTY);
    let total: u64 = chunks.iter().filter_map(|c| c.size).sum();
    let mut at = rect.left();
    for c in chunks {
        let width = if total > 0 { c.size.unwrap_or(0) as f32 / total as f32 * rect.width() } else { rect.width() };
        if c.done > 0 {
            ui.painter().rect_filled(Rect::from_min_size(pos2(at, rect.top()), vec2(width * part(c), rect.height())), 0.0, color(c.adapter.as_deref()));
        }
        at += width;
    }
}

pub fn map_columns(parts: usize) -> usize {
    ((parts as f32 * 3.0).sqrt().ceil() as usize).clamp(8, 32)
}

/// One cell for each part. A white frame marks parts that two connections race for.
pub fn chunk_map(ui: &Ui, rect: Rect, chunks: &[ChunkView], color: impl Fn(Option<&str>) -> Color32) {
    let columns = map_columns(chunks.len());
    let cell = rect.width() / columns as f32;
    for (i, c) in chunks.iter().enumerate() {
        let at = rect.min + vec2((i % columns) as f32 * cell, (i / columns) as f32 * 12.0);
        let full = Rect::from_min_size(at, vec2(cell - 2.0, 10.0));
        ui.painter().rect_filled(full, 0.0, EMPTY);
        if c.done > 0 {
            ui.painter().rect_filled(Rect::from_min_size(at, vec2(full.width() * part(c), 10.0)), 0.0, color(c.adapter.as_deref()));
        }
        if c.busy > 0 {
            ui.painter().rect_stroke(full, 0.0, Stroke::new(1.0, if c.busy > 1 { Color32::WHITE } else { Color32::from_white_alpha(89) }), StrokeKind::Inside);
        }
    }
}

/// The last minute. `under` is a second, thinner line on the same scale.
pub fn sparkline(ui: &Ui, rect: Rect, values: Option<&VecDeque<u64>>, under: Option<&VecDeque<u64>>, color: Color32) {
    let top = values.into_iter().chain(under).flatten().copied().max().unwrap_or(0).max(1_000_000) as f32;
    let line = |all: &VecDeque<u64>, stroke: Stroke| {
        let x = |i: usize| rect.right() - (all.len() - 1 - i) as f32 * rect.width() / 59.0;
        let points = all.iter().enumerate().map(|(i, v)| pos2(x(i), rect.bottom() - 1.0 - *v as f32 / top * (rect.height() - 2.0))).collect();
        ui.painter().add(Shape::line(points, stroke));
    };
    if let Some(u) = under {
        line(u, Stroke::new(1.0, DIM));
    }
    if let Some(v) = values {
        line(v, Stroke::new(1.25, color));
    }
}

pub type Sample = BTreeMap<String, u64>;

/// The adapters' speeds on top of each other.
pub fn stacked_area(ui: &Ui, rect: Rect, samples: &VecDeque<Sample>, top: u64, color: impl Fn(Option<&str>) -> Color32) {
    for f in [0.25, 0.5, 0.75] {
        ui.painter().hline(rect.x_range(), (rect.top() + rect.height() * f).round() + 0.5, Stroke::new(1.0, Color32::from_white_alpha(13)));
    }
    let ids: BTreeSet<&String> = samples.iter().flat_map(Sample::keys).collect();
    let x = |i: usize| rect.right() - (samples.len() - 1 - i) as f32 * rect.width() / 119.0;
    let y = |n: u64| rect.bottom() - n as f32 / top as f32 * (rect.height() - 4.0);
    let mut base = vec![0; samples.len()];
    for id in ids {
        let fill = color(Some(id)).gamma_multiply(0.75);
        let mut mesh = Mesh::default();
        for (i, s) in samples.iter().enumerate() {
            let n = mesh.vertices.len() as u32;
            mesh.colored_vertex(pos2(x(i), y(base[i])), fill);
            base[i] += s.get(id).copied().unwrap_or(0);
            mesh.colored_vertex(pos2(x(i), y(base[i])), fill);
            if i > 0 {
                mesh.add_triangle(n - 2, n - 1, n);
                mesh.add_triangle(n - 1, n, n + 1);
            }
        }
        ui.painter().add(mesh);
    }
}
