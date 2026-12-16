//! Soft color: the page's backdrop tint and the glow around the player ("ambient mode").
//! Both are meshes with per-vertex colors, so the CPU rasterizer blends them smoothly.

use crate::images::Glow;
use egui::{Color32, Mesh, Painter, Pos2, Rect, epaint::Vertex, pos2};

fn vertex(pos: Pos2, c: [f32; 3], a: f32) -> Vertex {
    let a = a.clamp(0.0, 1.0);
    Vertex { pos, uv: egui::epaint::WHITE_UV, color: Color32::from_rgba_unmultiplied(c[0] as u8, c[1] as u8, c[2] as u8, (a * 255.0) as u8) }
}

fn grid(painter: &Painter, area: Rect, nx: usize, ny: usize, hole: Rect, at: impl FnMut(Pos2) -> ([f32; 3], f32)) {
    let xs: Vec<f32> = (0..=nx).map(|i| area.left() + area.width() * i as f32 / nx as f32).collect();
    let ys: Vec<f32> = (0..=ny).map(|j| area.top() + area.height() * j as f32 / ny as f32).collect();
    grid_at(painter, &xs, &ys, hole, at);
}

/// A mesh over the grid lines `xs` × `ys`, colored per vertex; cells inside `hole` are skipped.
/// (Not the ones in its corners: those are round.)
fn grid_at(painter: &Painter, xs: &[f32], ys: &[f32], hole: Rect, mut at: impl FnMut(Pos2) -> ([f32; 3], f32)) {
    let mut mesh = Mesh::default();
    for y in ys {
        for x in xs {
            let p = pos2(*x, *y);
            let (c, a) = at(p);
            mesh.vertices.push(vertex(p, c, a));
        }
    }
    let row = xs.len() as u32;
    let (wide, tall) = (hole.shrink2(egui::vec2(0.0, crate::watch::ROUND)), hole.shrink2(egui::vec2(crate::watch::ROUND, 0.0)));
    for j in 0..ys.len().saturating_sub(1) as u32 {
        for i in 0..row.saturating_sub(1) {
            let k = j * row + i;
            // cells the opaque player covers would be painted over anyway
            let (p0, p1) = (mesh.vertices[k as usize].pos, mesh.vertices[(k + row + 1) as usize].pos);
            if [wide, tall].iter().any(|h| h.contains(p0) && h.contains(p1)) {
                continue;
            }
            mesh.indices.extend_from_slice(&[k, k + 1, k + row, k + 1, k + row + 1, k + row]);
        }
    }
    painter.add(mesh);
}

/// `n` steps from `a` to `b`, without `b` (the next run starts there).
fn steps(a: f32, b: f32, n: usize) -> impl Iterator<Item = f32> {
    (0..n).map(move |i| a + (b - a) * i as f32 / n as f32)
}

/// A tint washing down from the top-left of the window: the playing video's color, or the
/// brand red when nothing plays. Faint, so text stays easy to read.
pub fn backdrop(painter: &Painter, r: Rect, tint: Color32, dark: bool) {
    let b = Backdrop { r, tint, dark };
    grid(painter, r, 4, 4, Rect::NOTHING, |p| b.at(p));
}

/// The backdrop's parameters, kept so what's under a point can be worked out again.
#[derive(Clone, Copy, Debug)]
pub struct Backdrop {
    pub r: Rect,
    pub tint: Color32,
    pub dark: bool,
}

impl Backdrop {
    fn at(&self, p: Pos2) -> ([f32; 3], f32) {
        let (r, tint) = (self.r, self.tint);
        let c = [tint.r() as f32, tint.g() as f32, tint.b() as f32];
        let strength = if self.dark { 0.30 } else { 0.14 };
        if !r.contains(p) {
            return (c, 0.0);
        }
        let fx = (p.x - r.left()) / r.width().max(1.0);
        let fy = (p.y - r.top()) / r.height().max(1.0);
        // strongest in the top-left corner, gone by the bottom of `r` (the caller passes the
        // window's upper part only, so the rest isn't blended for nothing)
        let a = strength * (1.0 - fx * 0.6).max(0.0) * (1.0 - fy).max(0.0).powf(1.6);
        (c, a)
    }
}

/// The ambient glow's parameters (see [`ambient`]).
#[derive(Clone, Copy)]
pub struct Ambient<'a> {
    pub glow_rect: Rect,
    pub hole: Rect,
    pub bounds: Rect,
    pub glow: &'a Glow,
    pub strength: f32,
    pub dark: bool,
}

impl Ambient<'_> {
    fn reach(&self) -> f32 {
        (self.glow_rect.width() * 0.2).clamp(90.0, 240.0)
    }

    fn at(&self, p: Pos2) -> ([f32; 3], f32) {
        let (w, hole, reach) = (self.glow_rect, self.hole, self.reach());
        let u = (p.x - hole.left()) / hole.width();
        let v = (p.y - hole.top()) / hole.height();
        let c = vivid(self.glow.sample(u, v), self.dark);
        if !self.bounds.contains(p) {
            return (c, 0.0);
        }
        let dx = (w.left() - p.x).max(p.x - w.right()).max(0.0);
        let dy = (w.top() - p.y).max(p.y - w.bottom()).max(0.0);
        let d = ((dx * dx + dy * dy).sqrt() / reach).min(1.0);
        // strongest at the player, easing out to nothing at the far edge
        let t = 1.0 - d;
        (c, self.strength * t * t)
    }
}

/// A soft edge where scrolled content meets `strip`'s top: the page's own background (base
/// color, backdrop tint and glow, worked out per point) painted over it, opaque at the top
/// and fading out downward, times `amount` (0 = no fade).
pub fn fade_top(painter: &Painter, strip: Rect, bg: Color32, backdrop: Option<&Backdrop>, glow: Option<&Ambient>, amount: f32) {
    if amount <= 0.0 || strip.width() <= 0.0 || strip.height() <= 0.0 {
        return;
    }
    let xs: Vec<f32> = steps(strip.left(), strip.right(), 32).chain(std::iter::once(strip.right())).collect();
    let ys: Vec<f32> = steps(strip.top(), strip.bottom(), 10).chain(std::iter::once(strip.bottom())).collect();
    let base = [bg.r() as f32, bg.g() as f32, bg.b() as f32];
    let over = |c: [f32; 3], (top, a): ([f32; 3], f32)| [0, 1, 2].map(|i| c[i] * (1.0 - a) + top[i] * a);
    grid_at(painter, &xs, &ys, Rect::NOTHING, |p| {
        let mut c = base;
        if let Some(b) = backdrop {
            c = over(c, b.at(p));
        }
        if let Some(g) = glow {
            c = over(c, g.at(p));
        }
        let t = ((p.y - strip.top()) / strip.height()).clamp(0.0, 1.0);
        (c, amount * (1.0 - t) * (1.0 - t))
    });
}

/// The video's colors spilling out around the player, fading with distance, as YouTube's
/// ambient mode does. `glow_rect` is the player with its controls (the glow surrounds both
/// and shows under the controls too); `hole` the video itself, which is painted over it.
pub fn ambient(painter: &Painter, glow_rect: Rect, hole: Rect, bounds: Rect, glow: &Glow, strength: f32, dark: bool) {
    let amb = Ambient { glow_rect, hole, bounds, glow, strength, dark };
    let reach = amb.reach();
    let area = glow_rect.expand(reach).intersect(bounds);
    if area.width() <= 0.0 || area.height() <= 0.0 {
        return;
    }
    // grid lines on the player's edges, and fine steps through the fade, so it's smooth
    let w = glow_rect;
    let mut xs: Vec<f32> = steps(area.left(), w.left(), 16).chain(steps(w.left(), w.right(), 48)).chain(steps(w.right(), area.right(), 16)).collect();
    xs.push(area.right());
    let mut ys: Vec<f32> = steps(area.top(), w.top(), 16).chain(steps(w.top(), hole.bottom(), 28)).chain(steps(hole.bottom(), w.bottom(), 2)).chain(steps(w.bottom(), area.bottom(), 16)).collect();
    ys.push(area.bottom());
    xs.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    ys.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    grid_at(painter, &xs, &ys, hole, |p| amb.at(p));
}

/// A little more color, so light videos glow in their colors rather than a grey haze.
fn vivid(c: [f32; 3], _dark: bool) -> [f32; 3] {
    let l = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
    c.map(|v| (l + (v - l) * 1.25).clamp(0.0, 255.0))
}
